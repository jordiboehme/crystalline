/**
 * One account and every lever an admin has on it: display name, role,
 * Reflection level, state, write list, password reset, GitHub link and
 * delete, and what it holds in drafts.
 *
 * It has its own address, `/admin/users/<name>`, so it can be linked and the
 * back button closes it. Beside the table at wide widths, the whole page at
 * narrow ones; the list screen decides which.
 *
 * The panel reads the account with `GET /users/{name}`. The row the table
 * already holds is shown while that read runs, so opening a row draws at
 * once; the write list and drafts follow when the read answers.
 *
 * Opened from the list, the panel takes the focus on its heading; the list
 * hands it back to the row when the panel closes.
 *
 * Nothing here asks the server whether an action is allowed before offering
 * it; the server decides, and its sentence stands in the part that asked. The
 * one control left out is the caller's own deactivate, which is not a guess
 * about the rules but a refusal to offer somebody the key to lock themselves
 * out with.
 */

import type { UseMutationOptions } from "@tanstack/react-query";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { Link, useNavigate } from "react-router";

import type { DraftCount, PatchUserBody, Role, User } from "../api/model";
import type { AccountDetail, UsersPage } from "../api/users";
import {
  USERS_QUERY_KEY,
  deleteUser,
  fetchUser,
  patchUser,
  resetPassword,
  setUserWrites,
  unlinkUserGithub,
  userKey,
} from "../api/users";
import { focusLeft } from "../focusLeft";
import {
  BUTTON,
  CONTROL_HEIGHT,
  FIELD,
  FOCUS_RING,
  waiting,
} from "../components/primitives";
import { ReflectionLevelSelect } from "../components/ReflectionLevelSelect";
import { raiseForNone } from "../components/reflectionLevels";
import { formatDay } from "../format";
import { PASSWORD_RULE } from "../auth/passwordRule";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import type { Notice } from "./accounts";
import { ROLES, focusRefused, problemOf, signInWords } from "./accounts";
import { Answer } from "./AdminParts";
import { personLabelWithLogin } from "../people";
import { ProblemNotice } from "../components/ProblemNotice";
import { useIsHere } from "../useIsHere";
import { DestructiveAction } from "../components/DestructiveAction";
import { useQuestion } from "../useQuestion";

const SECONDARY = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.secondary}`;
const DANGER = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.destructive}`;
const TERM = "text-xs text-slate-500 dark:text-slate-400";

/** The parts of the panel that ask the server, each with its own answer. */
type Part =
  | "display"
  | "role"
  | "reflection"
  | "state"
  | "password"
  | "github"
  | "writes"
  | "delete";

type Answers = Partial<Record<Part, Notice | null>>;

/** The part a change came from. A role can carry a Reflection level along. */
function partOfPatch(body: PatchUserBody): Part {
  if (body.role) return "role";
  if (body.reflection) return "reflection";
  return typeof body.disabled === "boolean" ? "state" : "display";
}

/** The fields a change can carry. */
const FIELDS = ["role", "reflection", "disabled", "display"] as const;
type Field = (typeof FIELDS)[number];

/** The change with only the fields `keep` says yes to. */
function pick(
  body: PatchUserBody,
  keep: (field: Field) => boolean,
): PatchUserBody {
  return Object.fromEntries(
    FIELDS.filter((field) => body[field] != null && keep(field)).map(
      (field) => [field, body[field]],
    ),
  );
}

export function UserDetail({
  name,
  fromList,
  isSelf,
  listTo,
  focusOnOpen,
  added,
  onNotice,
  onDeleted,
}: {
  name: string;
  /** The row the table holds for this name, shown while the panel reads it. */
  fromList: User | undefined;
  isSelf: boolean;
  /** The list's address, with its search, filters and page. */
  listTo: string;
  /**
   * Whether to put the focus on the heading once it is drawn: true when the
   * panel was opened from the list, false for an address opened directly.
   * Read once; the list mounts one panel per account.
   */
  focusOnOpen: boolean;
  /** The account as the server answered when it was just added, to say so. */
  added: User | undefined;
  /**
   * Says something above the list, for an answer whose part is gone: the
   * account was deleted, or its panel was closed before the answer came.
   */
  onNotice: (notice: Notice) => void;
  /** Called when the account is gone, right before its row leaves the list. */
  onDeleted: () => void;
}) {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const account = useQuery({
    queryKey: userKey(name),
    queryFn: () => fetchUser(name),
    placeholderData: (): AccountDetail | undefined =>
      fromList && { user: fromList, writes: null, drafts: null, loaded: false },
  });

  // The heading takes the focus the first time it is drawn, whichever of
  // the two headings that is.
  const wantsFocus = useRef(focusOnOpen);
  const heading = useCallback((node: HTMLHeadingElement | null) => {
    if (node && wantsFocus.current) {
      wantsFocus.current = false;
      node.focus();
    }
  }, []);

  const invalidate = () =>
    refreshAfterWrite(queryClient, { queryKey: USERS_QUERY_KEY });

  // The account as a notice names it: "Display (login)", so the sentence says
  // who in words and still names the account exactly.
  const who = personLabelWithLogin(
    name,
    account.data?.user.display ?? fromList?.display,
  );

  const [answers, setAnswers] = useState<Answers>({});
  const here = useIsHere();
  /** Answer in the part that asked, or name the person above the list. */
  function answer(part: Part, notice: Notice) {
    if (here.current) {
      setAnswers((old) => ({ ...old, [part]: notice }));
    } else {
      onNotice(
        notice.kind === "problem"
          ? { ...notice, text: `${who}: ${notice.text}`, takesFocus: false }
          : { ...notice, takesFocus: false },
      );
    }
  }
  /** A new attempt takes the part's last answer away. */
  function ask(part: Part) {
    setAnswers((old) => ({ ...old, [part]: null }));
  }

  // The number of the last change sent per part, and per field: one role can
  // carry a Reflection level along. Only the last one gives an answer, and
  // only the last one of a field takes its value back.
  const turns = useRef(0);
  const sent = useRef<Partial<Record<Part, number>>>({});
  const sentField = useRef<Partial<Record<Field, number>>>({});
  // What the server has for a field while changes to it are on their way.
  const held = useRef<PatchUserBody>({});
  /** Forget what is held for these fields. */
  function release(fields: PatchUserBody) {
    held.current = pick(held.current, (field) => fields[field] == null);
  }
  /** Show a change in the panel and in every cached page. */
  function show(body: PatchUserBody) {
    queryClient.setQueryData<AccountDetail | null>(
      userKey(name),
      (one) => one && { ...one, user: withPatch(one.user, body) },
    );
    queryClient.setQueriesData<UsersPage>(
      { queryKey: [...USERS_QUERY_KEY, "page"] },
      (page) =>
        page && {
          ...page,
          users: page.users.map((row) =>
            row.name === name ? withPatch(row, body) : row,
          ),
        },
    );
  }
  const change: UseMutationOptions<
    unknown,
    Error,
    PatchUserBody,
    { turn: number; borrowed: boolean }
  > = {
    mutationFn: (body: PatchUserBody) => patchUser(name, body),
    // Optimistic for role, display, Reflection and state: shown at once,
    // taken back on refusal, resettled from the server.
    onMutate: async (body) => {
      const part = partOfPatch(body);
      ask(part);
      const turn = ++turns.current;
      sent.current[part] = turn;
      for (const field of FIELDS) {
        if (body[field] != null) sentField.current[field] = turn;
      }
      const one = queryClient.getQueryData<AccountDetail | null>(userKey(name));
      const current = one ?? account.data;
      if (current) {
        held.current = {
          ...pick(current.user, (field) => body[field] != null),
          ...held.current,
        };
      }
      await queryClient.cancelQueries({ queryKey: USERS_QUERY_KEY });
      // A panel still on the table's row has no copy of its own yet.
      if (!one && current) queryClient.setQueryData(userKey(name), current);
      show(body);
      return { turn, borrowed: !one };
    },
    onSuccess: (_saved, body, { turn }) => {
      const part = partOfPatch(body);
      const last = pick(body, (field) => sentField.current[field] === turn);
      release(last);
      // The server has the others now, should the newer change be refused.
      held.current = {
        ...held.current,
        ...pick(
          body,
          (field) => last[field] == null && held.current[field] != null,
        ),
      };
      // Again, for a read in between that still gave the old value.
      show(last);
      if (sent.current[part] !== turn) return;
      // Nothing to say to somebody who left the panel: the list shows it.
      if (!here.current) return;
      answer(part, {
        kind: "done",
        text:
          part === "state"
            ? `${body.disabled ? "Deactivated" : "Reactivated"} ${who}.`
            : "Saved",
      });
    },
    onError: (error, body, context) => {
      const part = partOfPatch(body);
      if (context) {
        const before = pick(
          held.current,
          (field) =>
            body[field] != null && sentField.current[field] === context.turn,
        );
        release(before);
        show(before);
        if (sent.current[part] !== context.turn) return;
        // Drop the borrowed copy, and the row shows through again.
        if (context.borrowed) {
          queryClient.removeQueries({ queryKey: userKey(name), exact: true });
        }
      }
      answer(part, problemOf(error));
    },
    onSettled: () => void invalidate(),
  };
  const patch = useMutation(change);
  // A mutation of its own: `isPending` tells about the latest change only, and
  // a new role must not free the state button while a deactivate runs.
  const patchState = useMutation(change);

  // Beside the mutation and not its variable: the mutation cache keeps
  // variables after the answer.
  const newPassword = useRef("");
  const reset = useMutation({
    mutationFn: () => resetPassword(name, newPassword.current),
    onMutate: () => {
      ask("password");
    },
    onSuccess: () => {
      answer("password", {
        kind: "done",
        text: `Replaced the password for ${who}. Its sessions and agent connections are signed out.`,
      });
      void invalidate();
    },
    onError: (error: Error) => {
      answer("password", problemOf(error));
    },
    onSettled: () => {
      newPassword.current = "";
    },
  });

  const unlink = useMutation({
    mutationFn: () => unlinkUserGithub(name),
    onMutate: () => {
      ask("github");
    },
    onSuccess: (warning) => {
      answer("github", {
        kind: warning ? "problem" : "done",
        text: warning
          ? `Unlinked ${who} from GitHub: ${warning}.`
          : `Unlinked ${who} from GitHub.`,
        takesFocus: true,
      });
      void invalidate();
    },
    onError: (error: Error) => {
      answer("github", problemOf(error));
    },
  });

  const writes = useMutation({
    mutationFn: (list: string[] | null) => setUserWrites(name, list),
    onMutate: () => {
      ask("writes");
    },
    onSuccess: (stored) => {
      queryClient.setQueryData<AccountDetail | null>(
        userKey(name),
        (old) => old && { ...old, writes: stored },
      );
      answer("writes", {
        kind: "done",
        text:
          stored === null
            ? `Removed the write list of ${who}.`
            : `Saved the write list of ${who}.`,
      });
    },
    onError: (error: Error) => {
      answer("writes", problemOf(error));
    },
  });

  const remove = useMutation({
    mutationFn: () => deleteUser(name),
    onMutate: () => {
      ask("delete");
    },
    onSuccess: () => {
      onNotice({ kind: "done", text: `Deleted ${who}.` });
      onDeleted();
      queryClient.removeQueries({ queryKey: userKey(name) });
      // Out of the lists at once, so the focus does not go back to a row
      // that is about to disappear.
      queryClient.setQueriesData<UsersPage>(
        { queryKey: [...USERS_QUERY_KEY, "page"] },
        (page) => {
          const users = page?.users.filter((row) => row.name !== name);
          return page && users && users.length < page.users.length
            ? { ...page, users, total: page.total - 1 }
            : page;
        },
      );
      void invalidate();
      // Replace, so the back button does not return to the deleted account.
      // Somebody who opened another account meanwhile stays there.
      if (here.current) void navigate(listTo, { replace: true });
    },
    onError: (error: Error) => {
      answer("delete", problemOf(error));
    },
  });

  const shown = account.data;

  return (
    <section
      aria-labelledby="user-detail-heading"
      className="flex min-w-0 flex-col gap-5 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <Link
        to={listTo}
        className={`self-start rounded text-sm text-link underline-offset-2 hover:underline ${FOCUS_RING}`}
      >
        Back to users
      </Link>

      {added && (
        <Answer
          notice={{
            kind: "done",
            text: `Added ${personLabelWithLogin(added.name, added.display)}.`,
          }}
        />
      )}

      {shown === undefined && account.isPending && (
        <p className="text-sm text-slate-500 dark:text-slate-400">
          Loading {name}...
        </p>
      )}

      {account.error && (
        <ProblemNotice
          error={account.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {shown === null && (
        <>
          <h2
            id="user-detail-heading"
            ref={heading}
            tabIndex={-1}
            className="text-section focus:outline-none"
          >
            No such account
          </h2>
          <p className="text-sm text-slate-500 dark:text-slate-400">
            There is no account named {name}.
          </p>
        </>
      )}

      {shown && (
        <AccountFields
          key={shown.user.name}
          detail={shown}
          heading={heading}
          isSelf={isSelf}
          answers={answers}
          onPatch={(body) =>
            (partOfPatch(body) === "state" ? patchState : patch).mutateAsync(
              body,
            )
          }
          changingState={patchState.isPending}
          onReset={(password) => {
            newPassword.current = password;
            return reset.mutateAsync();
          }}
          onResetToggled={() => {
            ask("password");
          }}
          resettingNow={reset.isPending}
          onUnlink={() => {
            unlink.mutate();
          }}
          unlinking={unlink.isPending}
          onWrites={(list) => writes.mutateAsync(list)}
          savingWrites={writes.isPending}
          onDelete={() => {
            remove.mutate();
          }}
        />
      )}
    </section>
  );
}

function AccountFields({
  detail,
  heading,
  isSelf,
  answers,
  onPatch,
  changingState,
  onReset,
  onResetToggled,
  resettingNow,
  onUnlink,
  unlinking,
  onWrites,
  savingWrites,
  onDelete,
}: {
  detail: AccountDetail;
  heading: (node: HTMLHeadingElement | null) => void;
  isSelf: boolean;
  answers: Answers;
  onPatch: (body: PatchUserBody) => Promise<unknown>;
  /** Whether a deactivate or a reactivate is on its way to the server. */
  changingState: boolean;
  onReset: (password: string) => Promise<unknown>;
  /** The password form was opened or cancelled: its last answer goes. */
  onResetToggled: () => void;
  /** Whether a new password is on its way to the server. */
  resettingNow: boolean;
  onUnlink: () => void;
  unlinking: boolean;
  onWrites: (list: string[] | null) => Promise<unknown>;
  savingWrites: boolean;
  onDelete: () => void;
}) {
  const account = detail.user;
  // What was typed, until the server has taken it: a change made elsewhere
  // (another tab, a refresh) never overwrites it, and neither does a refusal
  // that takes the optimistic name back. Without it the field follows the
  // account.
  const [typed, setTyped] = useState<string | null>(null);
  const display = typed ?? account.display;
  const displayInput = useRef<HTMLInputElement>(null);
  const [password, setPassword] = useState("");
  const [resetting, setResetting] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const question = useQuestion<"deactivate">();
  const deactivateText = useId();
  const unlinkText = useId();
  const deleteTrigger = useRef<HTMLButtonElement>(null);
  const lastSeen = account.last_seen ?? null;
  const deactivating = question.asking !== null && !account.disabled;
  // Deactivated from elsewhere while the question was open: it goes for good
  // and does not come back with a reactivate.
  const answeredElsewhere = question.asking !== null && account.disabled;
  const closeQuestion = question.close;
  useEffect(() => {
    if (answeredElsewhere) {
      closeQuestion(false, document.activeElement !== document.body);
    }
  });

  /** Send a change whose answer, good or bad, is said in its part. */
  function change(body: PatchUserBody) {
    onPatch(body).catch(() => undefined);
  }

  const passwordInput = useRef<HTMLInputElement>(null);
  // The button that opens the password form is not on the page while the form
  // is, so it takes the focus back when it is drawn again.
  const resetWantsFocus = useRef(false);
  const resetButton = useCallback((node: HTMLButtonElement | null) => {
    if (node && resetWantsFocus.current) {
      resetWantsFocus.current = false;
      node.focus();
    }
  }, []);

  function closeReset() {
    // Not from somebody who went on to another control meanwhile.
    const form = passwordInput.current?.form;
    resetWantsFocus.current =
      form != null && !focusLeft(form, document.activeElement);
    setPassword("");
    setResetting(false);
  }

  /** Close the question about the delete, with the focus back on what asked. */
  function closeDelete() {
    setConfirming(false);
    deleteTrigger.current?.focus();
  }

  return (
    <>
      <header>
        <h2
          id="user-detail-heading"
          ref={heading}
          tabIndex={-1}
          className="text-section focus:outline-none"
        >
          {account.display}
        </h2>
        <p className="font-mono text-sm text-slate-500 dark:text-slate-400">
          {account.name}
        </p>
      </header>

      <dl className="grid grid-cols-[auto_minmax(0,1fr)] items-baseline gap-x-4 gap-y-1 text-sm">
        <dt className={TERM}>Sign-in</dt>
        <dd>{signInWords(account.sign_in)}</dd>
        <dt className={TERM}>Last seen</dt>
        <dd className="tabular-nums">
          {lastSeen === null ? "Never" : formatDay(lastSeen)}
        </dd>
        {account.email && (
          <>
            <dt className={TERM}>Email</dt>
            <dd className="break-all">{account.email}</dd>
          </>
        )}
      </dl>

      <form
        className="flex flex-col gap-1"
        onSubmit={(event) => {
          event.preventDefault();
          if (display === account.display) return;
          onPatch({ display }).then(
            () => {
              setTyped((now) => (now === display ? null : now));
            },
            (error: Error) => {
              focusRefused(displayInput.current, error, 422);
            },
          );
        }}
      >
        <span className={TERM}>Display name</span>
        <div className="flex items-center gap-2">
          <input
            id={`display-${account.name}`}
            ref={displayInput}
            aria-label={`Display name for ${account.name}`}
            value={display}
            onChange={(event) => {
              const { value } = event.target;
              setTyped(value === account.display ? null : value);
            }}
            className={`min-w-0 flex-1 ${FIELD}`}
          />
          <button
            type="submit"
            aria-label={`Save display for ${account.name}`}
            aria-disabled={display === account.display}
            className={SECONDARY}
          >
            Save
          </button>
        </div>
        <Answer notice={answers.display} />
      </form>

      <div data-part="role" className="flex flex-col gap-1">
        <span className={TERM}>Role</span>
        <select
          id={`role-${account.name}`}
          aria-label={`Role for ${account.name}`}
          value={account.role}
          onChange={(event) => {
            const role = event.target.value as Role;
            const reflection = raiseForNone(role, account.reflection);
            change(
              reflection === account.reflection
                ? { role }
                : { role, reflection },
            );
          }}
          className={FIELD}
        >
          {ROLES.map((role) => (
            <option key={role} value={role}>
              {role}
            </option>
          ))}
        </select>
        <Answer notice={answers.role} />
      </div>

      <div data-part="reflection" className="flex flex-col gap-1">
        <span className={TERM}>Reflection</span>
        <ReflectionLevelSelect
          label={`Reflection for ${account.name}`}
          knowledge={account.role}
          value={account.reflection}
          onChange={(reflection) => {
            change({ reflection });
          }}
        />
        <Answer notice={answers.reflection} />
      </div>

      <div data-part="state" className="flex flex-col gap-1">
        <span className={TERM}>State</span>
        <div className={`flex ${CONTROL_HEIGHT} items-center gap-3 text-sm`}>
          <span>{account.disabled ? "Disabled" : "Active"}</span>
          {!isSelf && (
            // One button for both, so the focus stays on it when it turns
            // from one into the other.
            <button
              type="button"
              aria-label={`${account.disabled ? "Reactivate" : "Deactivate"} ${account.name}`}
              aria-expanded={account.disabled ? undefined : deactivating}
              aria-disabled={changingState}
              onClick={(event) => {
                if (changingState) return;
                if (account.disabled) {
                  question.close();
                  change({ disabled: false });
                } else {
                  question.ask("deactivate", event);
                }
              }}
              className={SECONDARY}
            >
              {account.disabled ? "Reactivate" : "Deactivate"}
            </button>
          )}
        </div>
        {deactivating && (
          <DestructiveAction
            hideTrigger
            label="Deactivate"
            confirmLabel="Confirm deactivate"
            confirmAriaLabel={`Confirm deactivate of ${account.name}`}
            confirmDescribedBy={deactivateText}
            pending={changingState}
            details={
              <p id={deactivateText} className="text-sm wrap-anywhere">
                Signs {account.name} out and ends the agent connections. Its
                tokens work again after a reactivate.
              </p>
            }
            confirming
            onConfirmingChange={question.close}
            onConfirm={() => {
              change({ disabled: true });
            }}
          />
        )}
        <Answer notice={answers.state} />
      </div>

      <div data-part="password" className="flex flex-col gap-1">
        <span className={TERM}>Password</span>
        {resetting ? (
          <form
            className="flex flex-wrap items-center gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              if (resettingNow) return;
              onReset(password).then(closeReset, (error: Error) => {
                focusRefused(passwordInput.current, error, 422);
              });
            }}
            onKeyDown={(event) => {
              if (event.key !== "Escape" || resettingNow) return;
              event.stopPropagation();
              closeReset();
              onResetToggled();
            }}
          >
            <label className="sr-only" htmlFor={`password-${account.name}`}>
              New password for {account.name}
            </label>
            <input
              id={`password-${account.name}`}
              ref={passwordInput}
              type="password"
              autoComplete="new-password"
              required
              autoFocus
              aria-describedby={`password-help-${account.name}`}
              readOnly={resettingNow}
              value={password}
              onChange={(event) => {
                setPassword(event.target.value);
              }}
              className={`min-w-0 flex-1 ${FIELD}`}
            />
            <button
              type="submit"
              aria-label={`Set password for ${account.name}`}
              aria-disabled={resettingNow}
              className={SECONDARY}
            >
              Set
            </button>
            <button
              type="button"
              aria-label={`Cancel the password reset for ${account.name}`}
              aria-disabled={resettingNow}
              onClick={() => {
                // The request cannot be taken back, and its answer belongs
                // to this form.
                if (resettingNow) return;
                closeReset();
                onResetToggled();
              }}
              className={SECONDARY}
            >
              Cancel
            </button>
            <p
              id={`password-help-${account.name}`}
              className="basis-full text-xs text-slate-500 dark:text-slate-400"
            >
              {PASSWORD_RULE}
            </p>
            {resettingNow && (
              <p role="status" className="basis-full text-sm">
                Setting the password...
              </p>
            )}
          </form>
        ) : (
          <button
            ref={resetButton}
            type="button"
            onClick={() => {
              onResetToggled();
              setResetting(true);
            }}
            className={`self-start ${SECONDARY}`}
          >
            Reset password
          </button>
        )}
        {/* One place for both, so closing the form does not say it twice. */}
        <Answer notice={answers.password} />
      </div>

      <div data-part="github" className="flex flex-col gap-1">
        <span className={TERM}>GitHub</span>
        <div className="flex min-h-8 flex-wrap items-center gap-3 text-sm">
          <span>{account.github_linked ? "Linked" : "Not linked"}</span>
          {account.github_linked && (
            <DestructiveAction
              label="Unlink"
              ariaLabel={`Unlink ${account.name} from GitHub`}
              confirmLabel="Confirm unlink"
              confirmAriaLabel={`Confirm unlink of ${account.name} from GitHub`}
              confirmDescribedBy={unlinkText}
              pending={unlinking}
              details={
                <p id={unlinkText} className="wrap-anywhere">
                  Until {account.name} links again, their shared work cannot
                  carry their GitHub name, and they have no access that comes
                  from their GitHub account.
                </p>
              }
              onConfirm={onUnlink}
            />
          )}
        </div>
        <Answer notice={answers.github} />
      </div>

      <WriteList
        name={account.name}
        loaded={detail.loaded}
        stored={detail.writes}
        saving={savingWrites}
        answer={answers.writes}
        onSave={onWrites}
      />

      <Drafts loaded={detail.loaded} drafts={detail.drafts} />

      {/*
        Two steps rather than a browser confirm: a dialog the browser owns
        cannot be reached by a test, cannot be styled and cannot be dismissed
        by the keyboard the way the rest of this screen can.
      */}
      <div
        data-part="delete"
        className="flex flex-wrap items-center gap-2 border-t border-slate-200 pt-4 dark:border-slate-800"
        onKeyDown={(event) => {
          if (event.key === "Escape" && confirming) {
            event.stopPropagation();
            closeDelete();
          }
        }}
        onBlur={(event) => {
          // Only when the focus really landed somewhere else: a `focusout`
          // with no destination is what a click looks like mid-flight, and
          // closing there would eat the second click this exists to require.
          if (
            confirming &&
            focusLeft(event.currentTarget, event.relatedTarget)
          ) {
            setConfirming(false);
          }
        }}
      >
        <button
          ref={deleteTrigger}
          type="button"
          aria-label={`Delete ${account.name}`}
          aria-expanded={confirming}
          onClick={() => {
            setConfirming(true);
          }}
          className={DANGER}
        >
          Delete
        </button>
        {confirming && (
          <>
            <button
              type="button"
              aria-label={`Confirm delete of ${account.name}`}
              autoFocus
              onClick={() => {
                // The confirm goes away, so the focus waits where it began.
                closeDelete();
                onDelete();
              }}
              className={DANGER}
            >
              Confirm delete
            </button>
            <button
              type="button"
              aria-label={`Keep ${account.name}`}
              onClick={closeDelete}
              className={SECONDARY}
            >
              Keep
            </button>
          </>
        )}
        <Answer notice={answers.delete} />
      </div>
    </>
  );
}

/** The entries typed into the write list field, split at commas. */
function writeEntries(text: string): string[] {
  return text
    .split(",")
    .map((entry) => entry.trim())
    .filter((entry) => entry !== "");
}

/**
 * The domains the account may write to. No list means it writes wherever its
 * role and memberships allow; a list only lowers that. Typed as entries
 * separated by commas, each a domain name or a name prefix ending in `*`;
 * the server checks them as `crystalline users writes` does.
 */
function WriteList({
  name,
  loaded,
  stored,
  saving,
  answer,
  onSave,
}: {
  name: string;
  loaded: boolean;
  stored: string[] | null;
  saving: boolean;
  answer: Notice | null | undefined;
  onSave: (list: string[] | null) => Promise<unknown>;
}) {
  const input = useRef<HTMLInputElement>(null);
  const removeButton = useRef<HTMLButtonElement>(null);
  const sent = useRef(false);
  function save(list: string[] | null) {
    // `saving` is drawn a moment after the send.
    if (saving || sent.current) return;
    sent.current = true;
    onSave(list)
      .then(
        () => {
          if (list !== null) return;
          // The button that removed the list goes with it.
          const at = document.activeElement;
          if (at === document.body || at === removeButton.current) {
            input.current?.focus();
          }
        },
        (error: Error) => {
          focusRefused(input.current, error, 422);
        },
      )
      .finally(() => {
        sent.current = false;
      });
  }
  const storedText = (stored ?? []).join(", ");
  const [text, setText] = useState(storedText);
  const [base, setBase] = useState(storedText);
  // A list changed elsewhere replaces the field while nothing is typed in
  // it, and a save shows the list as stored (sorted, repeats gone).
  if (storedText !== base) {
    setBase(storedText);
    const typed = [...new Set(writeEntries(text))].sort().join(", ");
    if (text === base || typed === [...(stored ?? [])].sort().join(", ")) {
      setText(storedText);
    }
  }
  const entries = writeEntries(text);
  const unchanged =
    [...new Set(entries)].sort().join(", ") ===
    [...(stored ?? [])].sort().join(", ");

  return (
    <form
      className="flex flex-col gap-1"
      onSubmit={(event) => {
        event.preventDefault();
        if (saving || unchanged) return;
        save(entries.length === 0 ? null : entries);
      }}
    >
      <span className={TERM}>Write list</span>
      {!loaded ? (
        <p className="text-sm text-slate-500 dark:text-slate-400">Loading...</p>
      ) : (
        <>
          <p className="text-sm text-slate-600 dark:text-slate-300">
            {stored === null
              ? "No list: it writes wherever its role and memberships allow."
              : "It writes only to these domains."}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <input
              ref={input}
              aria-label={`Write list for ${name}`}
              value={text}
              autoComplete="off"
              placeholder="eng, agents-*"
              onChange={(event) => {
                setText(event.target.value);
              }}
              className={`min-w-0 flex-1 font-mono ${FIELD}`}
            />
            <button
              type="submit"
              aria-label={`Save write list for ${name}`}
              // Not `disabled`: after a save nothing is changed, and the
              // focus stays on the button.
              aria-disabled={unchanged || saving}
              className={SECONDARY}
            >
              Save
            </button>
            {stored !== null && (
              <button
                ref={removeButton}
                type="button"
                aria-label={`Remove the write list of ${name}`}
                {...waiting(saving)}
                onClick={() => {
                  save(null);
                }}
                className={SECONDARY}
              >
                Remove
              </button>
            )}
          </div>
          <Answer notice={answer} />
        </>
      )}
    </form>
  );
}

/**
 * What the account holds in drafts, counted per domain. Read only: the
 * drafts are the person's own.
 */
function Drafts({
  loaded,
  drafts,
}: {
  loaded: boolean;
  drafts: DraftCount[] | null;
}) {
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span className={TERM}>Drafts</span>
      {!loaded ? (
        <p className="text-slate-500 dark:text-slate-400">Loading...</p>
      ) : drafts === null ? (
        <p className="text-slate-600 dark:text-slate-300">
          The drafts could not be read.
        </p>
      ) : drafts.length === 0 ? (
        <p className="text-slate-600 dark:text-slate-300">No drafts.</p>
      ) : (
        <ul className="flex flex-col gap-0.5">
          {drafts.map((row) => (
            <li key={row.domain}>
              <span className="font-mono">{row.domain}</span>:{" "}
              {row.count === 1 ? "1 draft" : `${String(row.count)} drafts`}
            </li>
          ))}
        </ul>
      )}
      <p className="text-slate-500 dark:text-slate-400">
        Drafts belong to the person, so they are only counted here. A delete
        keeps them under the name; end them afterwards on the list.
      </p>
    </div>
  );
}

/**
 * The optimistic copy of an account with a patch applied.
 *
 * Field by field rather than a spread, because the patch body says "leave this
 * alone" with an absent or null field and an account says nothing with null:
 * spreading one into the other would blank a role the admin never touched.
 */
function withPatch(account: User, body: PatchUserBody): User {
  const next: User = { ...account };
  if (body.role !== undefined && body.role !== null) {
    next.role = body.role;
  }
  if (body.reflection !== undefined && body.reflection !== null) {
    next.reflection = body.reflection;
  }
  if (body.display !== undefined && body.display !== null) {
    next.display = body.display;
  }
  if (body.disabled !== undefined && body.disabled !== null) {
    next.disabled = body.disabled;
  }
  return next;
}
