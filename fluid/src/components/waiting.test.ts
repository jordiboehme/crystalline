/**
 * A button that waits for an answer keeps the focus: it carries
 * `aria-disabled` from `waiting()`, never `disabled`, which would drop the
 * focus on `body`. This reads the source for a `disabled` that a running
 * request decides.
 *
 * Node-context code, so it typechecks under `tsconfig.node-test.json`.
 */

import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

import { expect, it } from "vitest";

const SRC = join(__dirname, "..");

/** The names a running request goes by in this code. */
const RUNNING =
  /pending|busy|saving|sending|fetching|loading|running|working|asking/i;

/**
 * Places where `disabled` is right although a request runs, each with its
 * reason. The key is the file and the expression.
 */
const ALLOWED: Record<string, string> = {
  "components/ShareDialogBody.tsx: !shareable || nothingPicked || identity.asking || domainLocked":
    "Nothing was sent: the question who is signed in runs before the button can be used.",
  "components/WithdrawProposalDialogBody.tsx: identity.asking":
    "Nothing was sent: the question who is signed in runs before the button can be used.",
};

/** The expression of every `disabled={...}` in `text`, braces matched. */
function disabledIn(text: string): string[] {
  const found: string[] = [];
  for (const match of text.matchAll(/(?<![\w-])disabled=\{/g)) {
    const start = match.index + match[0].length;
    let depth = 1;
    let at = start;
    while (depth > 0 && at < text.length) {
      depth += text[at] === "{" ? 1 : text[at] === "}" ? -1 : 0;
      at += 1;
    }
    found.push(
      text
        .slice(start, at - 1)
        .replace(/\s+/g, " ")
        .trim(),
    );
  }
  return found;
}

it("no control is disabled because a request runs", () => {
  const files = readdirSync(SRC, { recursive: true, encoding: "utf8" })
    .filter((path) => path.endsWith(".tsx") && !path.includes(".test."))
    .map((path) => path.replaceAll("\\", "/"));
  expect(files.length).toBeGreaterThan(100);
  const found = files.flatMap((path) =>
    disabledIn(readFileSync(join(SRC, path), "utf8"))
      .filter((expression) => RUNNING.test(expression))
      .map((expression) => `${path}: ${expression}`),
  );
  expect(found.filter((place) => !(place in ALLOWED))).toEqual([]);
  // A reason whose place is gone goes too.
  expect(Object.keys(ALLOWED).filter((key) => !found.includes(key))).toEqual(
    [],
  );
});
