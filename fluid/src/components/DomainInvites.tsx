/**
 * Invite links for one private domain, in its Members card: for someone who
 * has no account here yet.
 *
 * Drawn only where the members read says `can_invite`: an admin, or the
 * owner or a manager while the instance lets them make links, on a private
 * domain GitHub does not govern. A link from here is a link to this domain:
 * it sends instance role `none` for every maker, admins included, so the
 * person sees only the domains they are invited into, and membership here at
 * the level picked (the server keeps that level within the maker's own). An
 * admin who wants a wider role makes the link in Administration > Invites.
 *
 * A made link is shown once, with a copy button, and lives only in this
 * component's state, until Done or its revoke. The list under it is the caller's own pending links to
 * this domain, each with a revoke behind the two-step confirm. An admin's
 * other links live in Administration > Invites.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useId, useRef, useState } from "react";

import {
  INVITES_KEY,
  createInvite,
  fetchInvites,
  revokeInvite,
} from "../api/invites";
import { sameAccount } from "../api/members";
import type { Invite, MemberLevel } from "../api/model";
import { completeServerLink } from "../base";
import { focusAfterRemoval } from "../focusLeft";
import { formatInstant } from "../format";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { ShownOnce } from "../screens/AdminParts";
import { DestructiveAction } from "./DestructiveAction";
import { BUTTON, CONTROL_HEIGHT, FIELD, readiness } from "./primitives";
import { ProblemNotice } from "./ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

/** The levels a link may give here. */
const LEVELS: readonly { value: MemberLevel; label: string }[] = [
  { value: "viewer", label: "Viewer" },
  { value: "editor", label: "Editor" },
  { value: "manager", label: "Manager" },
];

const HINT = "text-xs text-slate-500 dark:text-slate-400";
const PRIMARY = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.primary}`;
const SECONDARY = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.secondary}`;

/** The name a link goes by: its label, or its number. */
function inviteName(invite: Invite): string {
  return invite.label ? invite.label : `link ${invite.id}`;
}

/** A link shown once, and the invite it belongs to. */
interface ShownLink {
  id: number;
  /** Says which link it is beside another one: two can have one label. */
  name: string;
  link: string;
}

export function DomainInvites({
  domain,
  myName,
  formOpen,
  onFormOpenChange,
  disabledReason,
}: {
  domain: string;
  myName: string | null;
  /** Whether the make form shows; the picker's "Invite someone new" opens it too. */
  formOpen: boolean;
  onFormOpenChange: (open: boolean) => void;
  disabledReason?: string | undefined;
}) {
  const ids = useId();
  const queryClient = useQueryClient();
  // The links still shown, the newest first.
  const [links, setLinks] = useState<ShownLink[]>([]);
  const [problem, setProblem] = useState<Error | string | null>(null);
  const [level, setLevel] = useState<MemberLevel>("viewer");
  const [label, setLabel] = useState("");
  const [days, setDays] = useState("7");
  const heading = useRef<HTMLHeadingElement>(null);
  // The button is not on the page while the form is, so it takes the focus
  // back when it is drawn again.
  const cancelled = useRef(false);
  const openButton = useCallback((node: HTMLButtonElement | null) => {
    if (node && cancelled.current) {
      cancelled.current = false;
      node.focus();
    }
  }, []);

  const invites = useQuery({ queryKey: INVITES_KEY, queryFn: fetchInvites });
  const refresh = () =>
    refreshAfterWrite(queryClient, { queryKey: INVITES_KEY });

  const create = useMutationOnce({
    // Never retried: a POST that committed and lost its answer would hold a
    // pending place with a link nobody sees.
    retry: false,
    // The link goes to state here and is not returned, so it never sits in
    // the mutation cache.
    mutationFn: async () => {
      const made = await createInvite({
        role: "none",
        domain,
        level,
        label: label.trim() === "" ? null : label.trim(),
        expires_in_days: Number(days),
      });
      const { id } = made.invite;
      const one: ShownLink = {
        id,
        name: made.invite.label
          ? `${made.invite.label}, link ${String(id)}`
          : `link ${String(id)}`,
        link: completeServerLink(made.link, made.relative),
      };
      setLinks((old) => [one, ...old]);
      return made.invite.id;
    },
    onSuccess: () => {
      setProblem(null);
      setLabel("");
      onFormOpenChange(false);
      void refresh();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const revoke = useMutation({
    mutationFn: (invite: Invite) => revokeInvite(invite.id),
    onSuccess: (_void, invite) => {
      setProblem(null);
      setLinks((old) => old.filter((one) => one.id !== invite.id));
      focusAfterRemoval(`${ids}-row-${String(invite.id)}`, heading.current);
      void refresh();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const mine = (invites.data?.invites ?? []).filter(
    (invite) =>
      invite.state === "pending" &&
      invite.domain === domain &&
      myName !== null &&
      sameAccount(invite.created_by, myName),
  );
  const disabled = disabledReason !== undefined || create.isPending;

  return (
    <section
      aria-labelledby={`${ids}-title`}
      className="flex flex-col gap-3 border-t border-slate-200 pt-4 dark:border-slate-800"
    >
      <h3
        ref={heading}
        id={`${ids}-title`}
        tabIndex={-1}
        className="scroll-mt-20 text-sm font-semibold focus:outline-none"
      >
        Invite links
      </h3>
      <p className="text-sm text-ink-3">
        For someone without an account here. A link works once. The person sees
        only the domains they are invited into.
      </p>
      {problem !== null && (
        <ProblemNotice
          error={problem}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {links.map((one) => (
        <ShownOnce
          key={one.id}
          label={links.length > 1 ? `Invite link (${one.name})` : "Invite link"}
          copyLabel={
            links.length > 1
              ? `Copy the invite link (${one.name})`
              : "Copy the invite link"
          }
          value={one.link}
          note={
            <p className="text-sm">
              Hand it over yourself. Crystalline sends no mail.
            </p>
          }
          onDone={() => {
            setLinks((old) => old.filter((other) => other !== one));
            heading.current?.focus();
          }}
        />
      ))}
      {formOpen ? (
        <form
          aria-label="Make an invite link"
          className="flex flex-wrap items-end gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            if (disabled) return;
            create.mutate();
          }}
        >
          <div className="flex flex-col gap-1 text-sm">
            <label htmlFor={`${ids}-access`}>{`Access in ${domain}`}</label>
            <select
              id={`${ids}-access`}
              // The form opens on a press, so the focus follows it here.
              autoFocus
              value={level}
              onChange={(event) => {
                setLevel(event.target.value as MemberLevel);
              }}
              className={FIELD}
            >
              {LEVELS.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </div>
          <div className="flex max-w-full flex-col gap-1 text-sm">
            <label htmlFor={`${ids}-label`}>Label</label>
            <input
              id={`${ids}-label`}
              autoComplete="off"
              placeholder="Who it is for"
              readOnly={create.isPending}
              value={label}
              onChange={(event) => {
                setLabel(event.target.value);
              }}
              className={`w-40 max-w-full ${FIELD}`}
            />
          </div>
          <div className="flex max-w-full flex-col gap-1 text-sm">
            <label htmlFor={`${ids}-days`}>Expires in days</label>
            <input
              id={`${ids}-days`}
              type="number"
              min={1}
              max={30}
              required
              readOnly={create.isPending}
              value={days}
              onChange={(event) => {
                setDays(event.target.value);
              }}
              className={`w-24 max-w-full ${FIELD}`}
            />
          </div>
          <button
            type="submit"
            {...readiness(disabledReason !== undefined, create.isPending)}
            aria-describedby={
              disabledReason !== undefined ? `${ids}-reason` : undefined
            }
            className={PRIMARY}
          >
            Make link
          </button>
          <button
            type="button"
            onClick={() => {
              cancelled.current = true;
              onFormOpenChange(false);
            }}
            className={SECONDARY}
          >
            Cancel
          </button>
          {disabledReason !== undefined && (
            <span id={`${ids}-reason`} className={HINT}>
              {disabledReason}
            </span>
          )}
        </form>
      ) : (
        <div>
          <button
            ref={openButton}
            type="button"
            onClick={() => {
              onFormOpenChange(true);
            }}
            className={SECONDARY}
          >
            Make an invite link
          </button>
        </div>
      )}
      {invites.error && (
        <ProblemNotice
          error={invites.error}
          message="The invite links could not be read."
        />
      )}
      {mine.length > 0 && (
        <ul aria-label="Your pending links" className="flex flex-col gap-2">
          {mine.map((invite) => (
            <li
              key={invite.id}
              id={`${ids}-row-${String(invite.id)}`}
              className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm"
            >
              <span className="font-medium break-words">
                {inviteName(invite)}
              </span>
              <span>{invite.level ?? "viewer"}</span>
              <span className={HINT}>
                {`Expires ${formatInstant(invite.expires_at)}`}
              </span>
              <DestructiveAction
                label="Revoke"
                ariaLabel={
                  invite.label
                    ? `Revoke ${invite.label} (link ${String(invite.id)})`
                    : `Revoke link ${String(invite.id)}`
                }
                confirmLabel="Confirm revoke"
                confirmAriaLabel={`Confirm revoke of link ${String(invite.id)}`}
                pending={revoke.isPending && revoke.variables.id === invite.id}
                disabledReason={disabledReason}
                onConfirm={() => {
                  revoke.mutate(invite);
                }}
              />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
