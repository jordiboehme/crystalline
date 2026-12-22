/**
 * The last question before several Reflections move away from one old server:
 * its address is typed once for all of its domains.
 *
 * The rows are closed, so it says what it covers: the domains, and how many
 * of their files are set aside or stay on GitHub.
 *
 * The server never sees what was typed, so it is compared here, the way a
 * person expects (`homeKey`). The text goes with the form, and the form goes
 * when the selection needs a new check.
 */

import type { ReactElement } from "react";
import { useId, useState } from "react";

import { homeKey } from "../api/reflectionTakeover";
import { plural } from "../format";
import { BUTTON, FIELD, FOCUS_RING } from "./primitives";
import type { ServerGroup } from "./takeoverBatch";

/** More names than this are folded behind their count. */
const NAMES_SHOWN = 8;

export function TakeoverConfirm({
  group: { home, domains, setAside, tooLarge },
  onConfirm,
}: {
  group: ServerGroup;
  onConfirm: () => void;
}): ReactElement {
  const count = plural(domains.length, "domain", "domains");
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
      className="flex flex-col items-start gap-2 py-4 text-sm first:pt-0 last:pb-0"
    >
      {domains.length > NAMES_SHOWN ? (
        <details>
          <summary
            id={`${id}-domains`}
            className={`cursor-pointer rounded ${FOCUS_RING}`}
          >
            {count}
          </summary>
          <p className="pt-1 wrap-anywhere">{domains.join(", ")}</p>
        </details>
      ) : (
        <p id={`${id}-domains`} className="wrap-anywhere">
          {`${count}: ${domains.join(", ")}`}
        </p>
      )}
      {setAside + tooLarge > 0 && (
        <div id={`${id}-files`} className="tabular-nums">
          {setAside > 0 && (
            <p>
              {`${plural(setAside, "file is", "files are")} set aside, not deleted.`}
            </p>
          )}
          {tooLarge > 0 && (
            <p>
              {tooLarge === 1
                ? "1 file is too large and stays on GitHub."
                : `${String(tooLarge)} files are too large and stay on GitHub.`}
            </p>
          )}
        </div>
      )}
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
          aria-describedby={[
            `${id}-domains`,
            ...(setAside + tooLarge > 0 ? [`${id}-files`] : []),
            ...(matches ? [] : [`${id}-blocked`]),
          ].join(" ")}
          className={`${BUTTON.destructive} aria-disabled:cursor-default aria-disabled:opacity-50 aria-disabled:hover:bg-transparent dark:aria-disabled:hover:bg-transparent`}
        >
          {`Take over ${count}`}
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
