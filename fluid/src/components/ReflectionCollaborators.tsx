/**
 * The Reflection collaborators of one domain kept as files: accounts given
 * the Reflection `reader` or `contributor` level here, beside whatever their
 * engram access gives them. A grant opens no engram.
 *
 * Drawn only for a caller who manages the domain, because only that caller
 * receives the list (`reflection_collaborators` is null for everybody else
 * and on a domain kept in the database). No label here contains the invite
 * form's names ("Account", "Level"), so a substring match on those never
 * finds two controls.
 */

import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useId, useRef, useState } from "react";

import {
  membersKey,
  removeReflectionCollaborator,
  setReflectionCollaborator,
} from "../api/members";
import type { ReflectionGrant } from "../api/model";
import { focusAfterRemoval } from "../focusLeft";
import { formatDay } from "../format";
import { DestructiveAction } from "./DestructiveAction";
import { BUTTON, CONTROL_HEIGHT, FIELD, Field, waiting } from "./primitives";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { useMutationOnce } from "../query/useMutationOnce";
import { PersonName } from "./PersonName";
import { ProblemNotice } from "./ProblemNotice";

type GrantLevel = "reader" | "contributor";

const GRANT_LEVELS: GrantLevel[] = ["reader", "contributor"];

export function ReflectionCollaborators({
  domain,
  grants,
  disabledReason,
}: {
  domain: string;
  grants: ReflectionGrant[];
  disabledReason?: string | undefined;
}): ReactElement {
  const queryClient = useQueryClient();
  const headingId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const [problem, setProblem] = useState<Error | string | null>(null);
  const invalidate = () =>
    refreshAfterWrite(queryClient, { queryKey: membersKey(domain) });

  const granting = {
    mutationFn: ({ account, level }: { account: string; level: GrantLevel }) =>
      setReflectionCollaborator(domain, account, level),
    onSuccess: () => {
      setProblem(null);
      void invalidate();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  };
  const grant = useMutation(granting);
  // The form's own, so a change in a row does not hold it back.
  const add = useMutationOnce(granting);
  const remove = useMutation({
    mutationFn: (account: string) =>
      removeReflectionCollaborator(domain, account),
    onSuccess: (_void, account) => {
      setProblem(null);
      focusAfterRemoval(grantRowId(account), heading.current);
      void invalidate();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  return (
    <section aria-labelledby={headingId} className="flex flex-col gap-2">
      <h3
        ref={heading}
        id={headingId}
        tabIndex={-1}
        className="scroll-mt-20 text-sm font-semibold focus:outline-none"
      >
        Reflection collaborators
      </h3>
      <p className="text-sm text-ink-3">
        People who read or edit this domain&apos;s Reflection without reading
        its engrams.
      </p>
      {problem !== null && (
        <ProblemNotice
          error={problem}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {grants.length === 0 ? (
        <p className="text-sm text-slate-500 dark:text-slate-400">
          No Reflection collaborators yet.
        </p>
      ) : (
        <div className="overflow-x-auto">
          <table
            aria-labelledby={headingId}
            // Tighter on a phone, so that Remove is in view.
            className="w-full text-left text-sm max-sm:[&_:is(td,th)]:px-1 max-sm:[&_:is(td,th):first-child]:pl-0 max-sm:[&_:is(td,th):last-child]:pr-0 max-sm:[&_select]:px-1"
          >
            <thead className="text-caption font-semibold text-slate-500 dark:text-slate-400">
              <tr>
                <th scope="col" className="px-2 py-2">
                  Account
                </th>
                <th scope="col" className="px-2 py-2">
                  Reflection
                </th>
                <th scope="col" className="px-2 py-2 max-sm:hidden">
                  Added
                </th>
                <th scope="col" className="px-2 py-2">
                  Actions
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
              {grants.map((row) => (
                <GrantRow
                  key={row.account}
                  row={row}
                  pending={
                    (grant.isPending &&
                      grant.variables?.account === row.account) ||
                    (remove.isPending && remove.variables === row.account)
                  }
                  disabledReason={disabledReason}
                  onLevel={(level) => {
                    setProblem(null);
                    grant.mutate({ account: row.account, level });
                  }}
                  onRemove={() => {
                    setProblem(null);
                    remove.mutate(row.account);
                  }}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}
      <AddCollaborator
        pending={add.isPending}
        disabledReason={disabledReason}
        onAdd={(account, level, onDone) => {
          setProblem(null);
          add.mutate({ account, level }, { onSuccess: onDone });
        }}
      />
    </section>
  );
}

/** The row, for the focus when it goes. */
function grantRowId(account: string): string {
  return `collaborator-row-${account}`;
}

function GrantRow({
  row,
  pending,
  disabledReason,
  onLevel,
  onRemove,
}: {
  row: ReflectionGrant;
  pending: boolean;
  disabledReason?: string | undefined;
  onLevel: (level: GrantLevel) => void;
  onRemove: () => void;
}): ReactElement {
  const selectId = useId();
  return (
    <tr id={grantRowId(row.account)} className="align-top">
      <th
        scope="row"
        className="px-2 py-2 font-normal max-sm:min-w-14 max-sm:wrap-anywhere"
      >
        <PersonName
          login={row.account}
          display={row.account_display}
          withLogin
        />
      </th>
      <td className="px-2 py-2">
        <label htmlFor={selectId} className="sr-only">
          {`Reflection access for ${row.account}`}
        </label>
        <select
          id={selectId}
          value={row.level}
          disabled={disabledReason !== undefined}
          {...waiting(pending)}
          onChange={(event) => {
            if (pending) return;
            onLevel(event.target.value as GrantLevel);
          }}
          className={`${FIELD} aria-disabled:cursor-default aria-disabled:opacity-50`}
        >
          {GRANT_LEVELS.map((level) => (
            <option key={level} value={level}>
              {level}
            </option>
          ))}
        </select>
      </td>
      <td className="px-2 py-2 tabular-nums max-sm:hidden">
        {formatDay(row.added_at)}
      </td>
      <td className="px-2 py-2">
        <DestructiveAction
          label="Remove"
          confirmLabel="Confirm remove"
          ariaLabel={`Remove ${row.account}`}
          confirmAriaLabel={`Confirm remove ${row.account}`}
          pending={pending}
          disabledReason={disabledReason}
          onConfirm={onRemove}
        />
      </td>
    </tr>
  );
}

function AddCollaborator({
  pending,
  disabledReason,
  onAdd,
}: {
  pending: boolean;
  disabledReason?: string | undefined;
  /** `onDone` runs once the server has taken it: a refused name stays. */
  onAdd: (account: string, level: GrantLevel, onDone: () => void) => void;
}): ReactElement {
  const [account, setAccount] = useState("");
  const [level, setLevel] = useState<GrantLevel>("reader");
  const nameField = useId();
  const levelField = useId();
  const disabled = pending || disabledReason !== undefined;
  return (
    <form
      className="flex flex-wrap items-end gap-3 pt-2"
      onSubmit={(event) => {
        event.preventDefault();
        const trimmed = account.trim();
        if (trimmed === "" || disabled) {
          return;
        }
        onAdd(trimmed, level, () => {
          setAccount("");
        });
      }}
    >
      <Field id={nameField} label="Collaborator">
        <input
          id={nameField}
          required
          autoComplete="off"
          placeholder="login name"
          value={account}
          readOnly={disabled}
          onChange={(event) => {
            setAccount(event.target.value);
          }}
          className={`w-40 ${FIELD} read-only:cursor-default read-only:opacity-50`}
        />
      </Field>
      <Field id={levelField} label="Reflection access">
        <select
          id={levelField}
          value={level}
          disabled={disabledReason !== undefined}
          onChange={(event) => {
            setLevel(event.target.value as GrantLevel);
          }}
          className={FIELD}
        >
          {GRANT_LEVELS.map((option) => (
            <option key={option} value={option}>
              {option}
            </option>
          ))}
        </select>
      </Field>
      <button
        type="submit"
        aria-disabled={disabled}
        className={`${CONTROL_HEIGHT} ${BUTTON.secondary}`}
      >
        Add collaborator
      </button>
    </form>
  );
}
