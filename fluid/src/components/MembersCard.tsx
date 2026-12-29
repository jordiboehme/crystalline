/**
 * Who owns this domain and who is invited into it, while it is private.
 *
 * Whether it is private at all is decided one card further down the page, in
 * the danger zone beside unregistering it: both are losses that ask for the
 * domain's name to be typed, and this card is where a team is administered
 * rather than where one is taken apart. The state itself is still said here,
 * in the caption beside the heading, because everything below it reads
 * differently depending on the answer.
 *
 * `GET /domains/{domain}/members` carries no "what may I do here" field, and
 * none is coming: the capability probe idiom this app already uses elsewhere
 * (the share surfaces' `canShare`) is a whole-instance answer, and a private
 * domain's rights are per-domain. So this card derives its own from three
 * things it already has - `owner` and the caller's own row in `members`, both
 * off the one read every render makes anyway, and the admin flag off
 * `/auth/me` - rather than hand-writing a `my_level` shape or waiting for one.
 * The one exception is `can_invite`: whether an invite link can be made
 * here turns on an instance setting this side cannot see, so the server
 * says it, from the same gates `POST /invites` applies.
 *
 * Every control it draws from that derivation is still refused by the server
 * if the derivation is ever wrong, and a refusal renders in the server's own
 * words rather than vanishing the control that earned it - this card asks
 * first and shows what happened, it never guesses in place of asking.
 *
 * Nothing here draws for a stranger to a private domain: `require_domain_read`
 * answers a private domain the same 404 an unregistered name gets, so a
 * caller who cannot see it never gets far enough for `DomainHome` to mount
 * this at all. Every caller who does reach it is already the owner, a member
 * at some level, or an instance admin.
 *
 * A domain that is SHARED has no owner and no members to administer - the
 * server's own words, "membership only decides anything while a domain is
 * private" - so the card draws that state plainly instead of an empty table.
 *
 * Two actions here are destructive enough to ask twice, in the confirm
 * pattern this app uses everywhere else (`DestructiveAction`, `Profile.tsx`'s
 * `TokenRow`): removing a member (or leaving, which is the same call naming
 * yourself) and handing the domain to somebody else.
 *
 * Leaving, or handing the domain away while you were the one holding it, ends
 * this account's own reach into it - the page under this card is about to be
 * a wrong address for whoever just acted, the same way an unregistered
 * domain's own page becomes one. Both follow that precedent: invalidate the
 * listing every sidebar and switcher draws from, and leave for `/` rather
 * than sit on a page that is about to refuse to load. Two callers keep the
 * page instead, because neither actually lost anything: an admin who leaves
 * its own membership row still holds `Own` on every domain regardless (`decide`
 * answers `Own` for any admin before it ever looks at the acl), and an owner
 * who "transfers" the domain to itself changed nothing.
 *
 * `capabilities.readOnly` is a certainty this side already holds, unlike a
 * per-domain right - so the four mutations below are disabled rather than
 * offered-then-refused, each with the read-only reason as its own accessible
 * description (`READ_ONLY_REASON`), the same shape `Profile.tsx` gives a
 * verb a read-only instance will not run.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useRef, useState } from "react";
import { useNavigate } from "react-router";

import { DOMAINS_QUERY_KEY } from "../api/domains";
import {
  fetchMembers,
  governanceOf,
  membersKey,
  removeMember,
  sameAccount,
  setMember,
  setOwner,
} from "../api/members";
import type { DomainMember, MemberLevel, ReflectionLevel } from "../api/model";
import { useAuth } from "../auth/AuthContext";
import { focusAfterRemoval } from "../focusLeft";
import { formatDay } from "../format";
import { DestructiveAction, READ_ONLY_REASON } from "./DestructiveAction";
import { DomainInvites } from "./DomainInvites";
import { GovernedMembers } from "./GovernedMembers";
import { PeoplePicker } from "./PeoplePicker";
import { BUTTON, CONTROL_HEIGHT, FIELD, Field, readiness } from "./primitives";
import { ReflectionCollaborators } from "./ReflectionCollaborators";
import { ReflectionLevelSelect } from "./ReflectionLevelSelect";
import {
  raiseForNone,
  reflectionAfter,
  reflectionWords,
} from "./reflectionLevels";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { useMutationOnce } from "../query/useMutationOnce";
import { PersonName } from "./PersonName";
import { ProblemNotice } from "./ProblemNotice";

/**
 * Every knowledge level a member can be invited at, or moved to, least to
 * most. `none` sees no engram; the Reflection level beside it decides what
 * such a member works on.
 */
const LEVELS: MemberLevel[] = ["none", "viewer", "editor", "manager"];

/** What this caller may do here, derived from the one read every render makes. */
interface MyStanding {
  /** Owner or admin: may transfer, and may reach the visibility control the danger zone draws. */
  own: boolean;
  /** Manage right or above: may invite, change a level, remove another member. */
  manage: boolean;
  /** This account's own row, when it has one - null for the owner and for an admin with none. */
  mine: DomainMember | null;
}

function myStanding(
  members: DomainMember[],
  owner: string | null,
  isAdmin: boolean,
  myName: string | null,
): MyStanding {
  const mine =
    myName === null
      ? null
      : (members.find((m) => sameAccount(m.principal, myName)) ?? null);
  const own =
    isAdmin ||
    (myName !== null && owner !== null && sameAccount(owner, myName));
  const manage = own || mine?.level === "manager";
  return { own, manage, mine };
}

export function MembersCard({ domain }: { domain: string }) {
  const { user, capabilities } = useAuth();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [problem, setProblem] = useState<Error | string | null>(null);
  const [inviteFormOpen, setInviteFormOpen] = useState(false);
  const heading = useRef<HTMLHeadingElement>(null);

  const query = useQuery({
    queryKey: membersKey(domain),
    queryFn: () => fetchMembers(domain),
  });

  const invalidate = () =>
    refreshAfterWrite(queryClient, { queryKey: membersKey(domain) });

  /** Leaving, or being transferred away from owning it: this account's own reach into the domain just ended. */
  function leftTheDomain() {
    void refreshAfterWrite(queryClient, { queryKey: DOMAINS_QUERY_KEY });
    void navigate("/");
  }

  const invite = useMutationOnce({
    mutationFn: ({
      principal,
      level,
      reflection,
    }: {
      principal: string;
      level: MemberLevel;
      reflection: ReflectionLevel;
    }) => setMember(domain, principal, level, reflection),
    onSuccess: () => {
      setProblem(null);
      void invalidate();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const relevel = useMutation({
    mutationFn: ({
      principal,
      level,
      reflection,
    }: {
      principal: string;
      level: MemberLevel;
      reflection: ReflectionLevel;
    }) => setMember(domain, principal, level, reflection),
    onSuccess: () => {
      setProblem(null);
      void invalidate();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const remove = useMutation({
    mutationFn: (principal: string) => removeMember(domain, principal),
    onSuccess: (_void, principal) => {
      setProblem(null);
      // An admin keeps `Own` on every domain regardless of its own row
      // (`decide` answers `Own` for any admin before it ever looks at the
      // acl), so an admin leaving its own membership has lost nothing here -
      // exactly the distinction `transfer`'s own success handler already
      // draws below.
      if (
        !capabilities.canAdminister &&
        user !== null &&
        sameAccount(principal, user.name)
      ) {
        leftTheDomain();
        return;
      }
      focusAfterRemoval(memberRowId(principal), heading.current);
      void invalidate();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  const transfer = useMutation({
    mutationFn: (owner: string) => setOwner(domain, owner),
    onSuccess: (_void, newOwner) => {
      setProblem(null);
      const previousOwner = query.data?.owner ?? null;
      const wasOwner =
        !capabilities.canAdminister &&
        user !== null &&
        previousOwner !== null &&
        sameAccount(previousOwner, user.name) &&
        // Transferring to yourself changes nothing - the same account still
        // owns it - so this is not the loss the other branch is for.
        !sameAccount(newOwner, user.name);
      if (wasOwner) {
        leftTheDomain();
        return;
      }
      void invalidate();
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  // Drawn only once the read behind it has landed, the way every other card
  // on this page is (`ProposalsCard`, the sync card): a read still in flight
  // is not a state worth a heading, and a read that was refused draws
  // nothing here rather than a second alert stacked under the domain
  // screen's own refusal - a private domain that 404s is already handled by
  // `DomainHome` itself, above this card.
  const data = query.data;
  if (!data) {
    return null;
  }

  // `owner` is optional on the wire (absent means null, exactly as
  // `undefined` and `null` mean the same "no owner" fact everywhere else in
  // this app): normalized once here so every reader below - the standing
  // this card derives, the transfer mutation's own check, the owner row - can
  // stay `string | null` rather than each re-deriving the same fallback.
  const owner = data.owner ?? null;
  const standing = myStanding(
    data.members,
    owner,
    capabilities.canAdminister,
    user?.name ?? null,
  );
  const isPrivate = data.visibility === "private";
  const governance = governanceOf(data);
  // On a domain GitHub governs, manager access comes from GitHub (admin or
  // maintain) or from being an instance admin; nobody owns such a domain.
  const governedManager =
    capabilities.canAdminister ||
    (user !== null &&
      (governance.githubPeople ?? []).some(
        (person) =>
          person.level === "manager" &&
          person.account !== null &&
          person.account !== undefined &&
          sameAccount(person.account, user.name),
      ));
  // `readOnly` is a certainty this side already holds, not a derived right -
  // see the constant's own doc for why that earns a different treatment
  // (disabled and explained, never simply offered and left to be refused).
  const disabledReason = capabilities.readOnly ? READ_ONLY_REASON : undefined;
  // The server's own answer to "would POST /invites make a link here for
  // me": false on a shared or governed domain, a read-only instance, and
  // for a manager while the instance keeps links to admins.
  const canInvite = data.can_invite === true;

  return (
    <section aria-labelledby="domain-members" className="flex flex-col gap-4">
      <div className="flex flex-wrap items-baseline gap-2">
        <h2
          ref={heading}
          id="domain-members"
          tabIndex={-1}
          className="scroll-mt-20 text-section focus:outline-none"
        >
          Members
        </h2>
        <span className="text-caption text-slate-500 dark:text-slate-400">
          {isPrivate ? "Private" : "Shared with everyone"}
        </span>
      </div>

      <p className="text-sm text-ink-3">
        Who may read this domain, and who may change it.
      </p>

      {problem !== null && (
        <ProblemNotice
          error={problem}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {governance.github ? (
        <GovernedMembers
          domain={domain}
          isPrivate={isPrivate}
          people={governance.githubPeople}
          overridden={governance.overridden}
          mayChoose={governedManager}
          fixedBy={governance.visibilityFixedBy}
          closedReason={governance.closedReason}
          archivedReason={governance.archivedReason}
          disabledReason={disabledReason}
        />
      ) : isPrivate ? (
        <>
          <OwnerRow
            domain={domain}
            owner={owner}
            ownerDisplay={data.owner_display ?? null}
            standing={standing}
            pending={transfer.isPending}
            disabledReason={disabledReason}
            onTransfer={(owner) => {
              setProblem(null);
              transfer.mutate(owner);
            }}
          />
          <MemberTable
            members={data.members}
            myName={user?.name ?? null}
            standing={standing}
            relevelPending={relevel.isPending}
            relevelTarget={relevel.variables?.principal}
            removePending={remove.isPending}
            removeTarget={remove.variables}
            disabledReason={disabledReason}
            onRelevel={(principal, level, reflection) => {
              setProblem(null);
              relevel.mutate({ principal, level, reflection });
            }}
            onRemove={(principal) => {
              setProblem(null);
              remove.mutate(principal);
            }}
          />
          {standing.manage && (
            <InviteForm
              domain={domain}
              owner={owner}
              canInvite={canInvite}
              onInviteNew={() => {
                setInviteFormOpen(true);
              }}
              ownerless={owner === null}
              isAdmin={capabilities.canAdminister}
              pending={invite.isPending}
              disabledReason={disabledReason}
              onInvite={(principal, level, reflection, onDone) => {
                setProblem(null);
                invite.mutate(
                  { principal, level, reflection },
                  { onSuccess: onDone },
                );
              }}
            />
          )}
          {canInvite && (
            <DomainInvites
              domain={domain}
              myName={user?.name ?? null}
              formOpen={inviteFormOpen}
              onFormOpenChange={setInviteFormOpen}
              disabledReason={disabledReason}
            />
          )}
        </>
      ) : (
        <p className="text-sm text-slate-500 dark:text-slate-400">
          Every account on this instance can read this domain.
        </p>
      )}
      {governance.reflectionCollaborators !== null && (
        <ReflectionCollaborators
          domain={domain}
          grants={governance.reflectionCollaborators}
          disabledReason={disabledReason}
        />
      )}
    </section>
  );
}

/** The account that owns this domain, honestly - including when there is none. */
function OwnerRow({
  domain,
  owner,
  ownerDisplay,
  standing,
  pending,
  disabledReason,
  onTransfer,
}: {
  domain: string;
  owner: string | null;
  ownerDisplay: string | null;
  standing: MyStanding;
  pending: boolean;
  disabledReason?: string | undefined;
  onTransfer: (owner: string) => void;
}) {
  return (
    <div className="flex flex-wrap items-center gap-2 text-sm">
      <span className="font-medium">Owner</span>
      {owner === null ? (
        <span className="text-slate-500 dark:text-slate-400">
          No owner - removed from the account roster.
        </span>
      ) : (
        <PersonName login={owner} display={ownerDisplay} withLogin />
      )}
      {/*
        No `owner !== null` clause: `set_owner` needs only `DomainRight::Own`
        and a private domain - it never inspects the current owner - and on
        an ownerless domain `standing.own` already reduces to exactly "is an
        admin", the owner clause of `own` having nothing to match. So this is
        already admin-or-owner-only without the extra guard, and dropping it
        is what gives an ownerless private domain a path back to having one.
      */}
      {standing.own && (
        <TransferOwnership
          domain={domain}
          owner={owner}
          pending={pending}
          disabledReason={disabledReason}
          onTransfer={onTransfer}
        />
      )}
    </div>
  );
}

/** Hand the domain to a different account, found with the people picker, and confirm. */
function TransferOwnership({
  domain,
  owner,
  pending,
  disabledReason,
  onTransfer,
}: {
  domain: string;
  owner: string | null;
  pending: boolean;
  disabledReason?: string | undefined;
  onTransfer: (owner: string) => void;
}) {
  const fieldId = useId();
  return (
    <DestructiveAction
      label="Transfer ownership"
      confirmLabel="Confirm transfer"
      pending={pending}
      disabledReason={disabledReason}
      requireValue
      onConfirm={(value) => {
        onTransfer(value.trim());
      }}
    >
      {(value, setValue) => (
        <>
          <label htmlFor={fieldId} className="sr-only">
            New owner
          </label>
          <PeoplePicker
            id={fieldId}
            domain={domain}
            owner={owner}
            pickFor="owner"
            autoFocus
            value={value}
            onChange={setValue}
            className={`w-48 ${FIELD}`}
          />
        </>
      )}
    </DestructiveAction>
  );
}

/** Every membership row: who, at what level, and what this caller may do about it. */
function MemberTable({
  members,
  myName,
  standing,
  relevelPending,
  relevelTarget,
  removePending,
  removeTarget,
  disabledReason,
  onRelevel,
  onRemove,
}: {
  members: DomainMember[];
  myName: string | null;
  standing: MyStanding;
  relevelPending: boolean;
  relevelTarget: string | undefined;
  removePending: boolean;
  removeTarget: string | undefined;
  disabledReason?: string | undefined;
  onRelevel: (
    principal: string,
    level: MemberLevel,
    reflection: ReflectionLevel,
  ) => void;
  onRemove: (principal: string) => void;
}) {
  if (members.length === 0) {
    return (
      <p className="text-sm text-slate-500 dark:text-slate-400">
        Nobody else is invited into this domain yet.
      </p>
    );
  }
  return (
    <div className="overflow-x-auto">
      {/* Tighter on a phone, so that Remove is in view beside the selects. */}
      <table className="w-full text-left text-sm max-sm:[&_:is(td,th)]:px-1 max-sm:[&_:is(td,th):first-child]:pl-0 max-sm:[&_:is(td,th):last-child]:pr-0 max-sm:[&_select]:px-1">
        <caption className="sr-only">Members</caption>
        <thead className="text-caption font-semibold text-slate-500 dark:text-slate-400">
          <tr>
            <th scope="col" className="px-2 py-2">
              Account
            </th>
            <th scope="col" className="px-2 py-2">
              Level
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
          {members.map((member) => {
            const isSelf =
              myName !== null && sameAccount(member.principal, myName);
            const mayRemove = standing.manage || isSelf;
            return (
              <MemberRow
                key={member.principal}
                member={member}
                isSelf={isSelf}
                mayRelevel={standing.manage}
                mayRemove={mayRemove}
                relevelPending={
                  relevelPending && relevelTarget === member.principal
                }
                removePending={
                  removePending && removeTarget === member.principal
                }
                disabledReason={disabledReason}
                onRelevel={(level, reflection) => {
                  onRelevel(member.principal, level, reflection);
                }}
                onRemove={() => {
                  onRemove(member.principal);
                }}
              />
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** The row, for the focus when it goes. */
function memberRowId(principal: string): string {
  return `member-row-${principal}`;
}

function MemberRow({
  member,
  isSelf,
  mayRelevel,
  mayRemove,
  relevelPending,
  removePending,
  disabledReason,
  onRelevel,
  onRemove,
}: {
  member: DomainMember;
  isSelf: boolean;
  mayRelevel: boolean;
  mayRemove: boolean;
  relevelPending: boolean;
  removePending: boolean;
  disabledReason?: string | undefined;
  onRelevel: (level: MemberLevel, reflection: ReflectionLevel) => void;
  onRemove: () => void;
}) {
  const selectId = useId();
  const reasonId = useId();
  const removeLabel = isSelf ? "Leave" : "Remove";
  return (
    <tr id={memberRowId(member.principal)} className="align-top">
      <th
        scope="row"
        className="px-2 py-2 font-normal max-sm:min-w-14 max-sm:wrap-anywhere"
      >
        <PersonName
          login={member.principal}
          display={member.principal_display}
          withLogin
        />
        {isSelf && (
          <span className="text-caption text-slate-500 dark:text-slate-400">
            {" (you)"}
          </span>
        )}
      </th>
      <td className="px-2 py-2">
        {mayRelevel ? (
          <>
            <label htmlFor={selectId} className="sr-only">
              {`Level for ${member.principal}`}
            </label>
            <select
              id={selectId}
              value={member.level}
              // `aria-disabled`, not `disabled`: a select taken fully out of
              // the tab order could never announce the reason it carries, and
              // one that waits keeps the focus. See `Layout.tsx`'s own
              // `ShareChanges` for the same call.
              aria-disabled={relevelPending || disabledReason !== undefined}
              aria-describedby={
                disabledReason !== undefined ? reasonId : undefined
              }
              onChange={(event) => {
                if (relevelPending || disabledReason !== undefined) {
                  return;
                }
                const level = event.target.value as MemberLevel;
                onRelevel(level, raiseForNone(level, member.reflection));
              }}
              className={`max-sm:w-21 ${FIELD} aria-disabled:cursor-default aria-disabled:opacity-50`}
            >
              {LEVELS.map((level) => (
                <option key={level} value={level}>
                  {level}
                </option>
              ))}
            </select>
            {disabledReason !== undefined && (
              <span id={reasonId} className="sr-only">
                {disabledReason}
              </span>
            )}
          </>
        ) : (
          member.level
        )}
      </td>
      <td className="px-2 py-2 max-sm:[&_select]:w-30">
        {mayRelevel ? (
          <ReflectionLevelSelect
            label={`Reflection for ${member.principal}`}
            knowledge={member.level}
            value={member.reflection}
            disabledReason={disabledReason}
            onChange={(reflection) => {
              onRelevel(member.level, reflection);
            }}
          />
        ) : (
          reflectionWords(member.level, member.reflection)
        )}
      </td>
      <td className="px-2 py-2 tabular-nums max-sm:hidden">
        {formatDay(member.added_at)}
      </td>
      <td className="px-2 py-2">
        {mayRemove && (
          <DestructiveAction
            label={removeLabel}
            confirmLabel={`Confirm ${removeLabel.toLowerCase()}`}
            ariaLabel={`${removeLabel} ${member.principal}`}
            confirmAriaLabel={`Confirm ${removeLabel.toLowerCase()} ${member.principal}`}
            pending={removePending}
            disabledReason={disabledReason}
            onConfirm={onRemove}
          />
        )}
      </td>
    </tr>
  );
}

/** Invite an account at a level, or - on an ownerless domain, for an admin - assign it a manager. */
function InviteForm({
  domain,
  owner,
  canInvite,
  onInviteNew,
  ownerless,
  isAdmin,
  pending,
  disabledReason,
  onInvite,
}: {
  domain: string;
  owner: string | null;
  /** Whether "Invite someone new" may follow a search that found nobody. */
  canInvite: boolean;
  onInviteNew: () => void;
  ownerless: boolean;
  isAdmin: boolean;
  pending: boolean;
  disabledReason?: string | undefined;
  /**
   * `onDone` runs once the server has taken it: the field below clears then,
   * not once it is merely sent, so a refusal leaves the typed name on screen
   * to be fixed instead of thrown away.
   */
  onInvite: (
    principal: string,
    level: MemberLevel,
    reflection: ReflectionLevel,
    onDone: () => void,
  ) => void;
}) {
  const assigning = ownerless && isAdmin;
  const [principal, setPrincipal] = useState("");
  const [level, setLevel] = useState<MemberLevel>(
    assigning ? "manager" : "viewer",
  );
  const [reflection, setReflection] = useState<ReflectionLevel>("default");
  const nameField = useId();
  const levelField = useId();
  const reflectionField = useId();
  const reasonId = useId();
  const disabled = pending || disabledReason !== undefined;

  return (
    <form
      className="flex flex-wrap items-end gap-3 border-t border-slate-200 pt-4 dark:border-slate-800"
      onSubmit={(event) => {
        event.preventDefault();
        const trimmed = principal.trim();
        if (trimmed === "" || disabled) {
          return;
        }
        onInvite(trimmed, level, raiseForNone(level, reflection), () => {
          setPrincipal("");
          setReflection("default");
        });
      }}
    >
      {assigning && (
        <p className="w-full text-sm text-slate-500 dark:text-slate-400">
          This domain has no owner. Invite someone as manager to administer it,
          or transfer ownership to assign one directly.
        </p>
      )}
      <Field id={nameField} label="Account">
        <PeoplePicker
          id={nameField}
          domain={domain}
          owner={owner}
          pickFor="member"
          value={principal}
          onChange={setPrincipal}
          // Read-only rather than disabled: there is no press to guard here,
          // and a native `readOnly` input refuses edits on its own while
          // staying in the tab order and announcing the reason - unlike
          // `disabled`, which would also take it out of the tab order for no
          // reason this field needs. A read-only picker does not search.
          // It is the same while the request runs, which clears the field.
          readOnly={disabled}
          describedBy={disabledReason !== undefined ? reasonId : undefined}
          noMatchAction={
            canInvite ? (
              <button
                type="button"
                onClick={onInviteNew}
                className={BUTTON.secondary}
              >
                Invite someone new
              </button>
            ) : undefined
          }
          className={`w-48 ${FIELD} read-only:cursor-default read-only:opacity-50`}
        />
      </Field>
      <Field id={levelField} label="Level">
        <select
          id={levelField}
          value={level}
          aria-disabled={disabledReason !== undefined}
          aria-describedby={disabledReason !== undefined ? reasonId : undefined}
          onChange={(event) => {
            if (disabledReason !== undefined) {
              return;
            }
            const next = event.target.value as MemberLevel;
            setLevel(next);
            setReflection((current) => reflectionAfter(next, current));
          }}
          className={`${FIELD} aria-disabled:cursor-default aria-disabled:opacity-50`}
        >
          {LEVELS.map((option) => (
            <option key={option} value={option}>
              {option}
            </option>
          ))}
        </select>
      </Field>
      <Field id={reflectionField} label="Reflection">
        <ReflectionLevelSelect
          id={reflectionField}
          label="Reflection"
          knowledge={level}
          value={reflection}
          disabledReason={disabledReason}
          onChange={setReflection}
        />
      </Field>
      <button
        type="submit"
        // `aria-disabled`, not `disabled`: `onSubmit` above already guards
        // the press (`if (trimmed === "" || disabled) return`), so the only
        // thing a native `disabled` attribute would add here is removing the
        // button from the tab order and silencing the reason it carries.
        {...readiness(
          disabledReason !== undefined || principal.trim() === "",
          pending,
        )}
        aria-describedby={disabledReason !== undefined ? reasonId : undefined}
        className={`${CONTROL_HEIGHT} ${BUTTON.primary}`}
      >
        {assigning ? "Assign manager" : "Invite"}
      </button>
      {disabledReason !== undefined && (
        <span id={reasonId} className="sr-only">
          {disabledReason}
        </span>
      )}
    </form>
  );
}
