/**
 * PACT.md does not exist yet: create it with a heading and open it in the
 * editor. A create never overwrites, so a pact written meanwhile by somebody
 * else is refused in the server's words.
 *
 * Two looks for one act: a secondary button on the Reflection home, and a
 * sidebar row ("Write the pact" in place of "How we write") everywhere else.
 */

import { useQueryClient } from "@tanstack/react-query";
import { BookOpen } from "lucide-react";
import type { ReactElement } from "react";
import { useNavigate } from "react-router";

import { saveReflection } from "../api/reflection";
import { PACT_PATH, invalidateReflection } from "../api/reflectionDomains";
import { reflectionEditRoute } from "../paths";
import { BUTTON, SIDE, waiting } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

export function WritePact({
  domain,
  look = "button",
}: {
  domain: string;
  look?: "button" | "row";
}): ReactElement {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const write = useMutationOnce({
    mutationFn: () =>
      saveReflection(domain, PACT_PATH, `# How we write about ${domain}\n`, {
        create: true,
      }),
    onSuccess: () => {
      invalidateReflection(queryClient, domain);
      void navigate(reflectionEditRoute(domain, PACT_PATH));
    },
  });
  const press = () => {
    if (write.isPending) return;
    write.mutate();
  };
  if (look === "row") {
    return (
      <>
        <button
          type="button"
          {...waiting(write.isPending)}
          onClick={press}
          className={`${SIDE.row} w-full aria-disabled:cursor-default aria-disabled:opacity-60`}
        >
          <BookOpen
            aria-hidden="true"
            size={16}
            strokeWidth={1.75}
            className={SIDE.icon}
          />
          Write the pact
        </button>
        {write.error && (
          <ProblemNotice
            error={write.error}
            className="rounded bg-red-50 px-2.5 py-1.5 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
          />
        )}
      </>
    );
  }
  return (
    <>
      <button
        type="button"
        {...waiting(write.isPending)}
        onClick={press}
        className={BUTTON.secondary}
      >
        Write the pact
      </button>
      {write.error && (
        <ProblemNotice
          error={write.error}
          inline
          className="ml-2 text-red-800 dark:text-red-200"
        />
      )}
    </>
  );
}
