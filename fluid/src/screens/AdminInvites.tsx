/**
 * Administration > Invites: links that let someone join this instance, each
 * used once.
 *
 * An admin makes a link for any role below admin, with an optional private
 * domain and the level it gives there. The link is shown once, in a field
 * with a copy button, and lives only in this screen's state: Done or leaving
 * the page takes it away for good. Without `service.public_url` the server
 * answers a path under the base path, which this page completes with the
 * address the browser opened it at. The token sits after `#`, so it never
 * reaches a log.
 *
 * The local-account choice is offered only where single sign-on or a proxy
 * names people, because otherwise every link makes a local account anyway.
 * The list says which way in the instance offers.
 *
 * Managers do not use this page: their links come from a domain's Members
 * card.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Fragment, useId, useRef, useState } from "react";

import { problemDetail } from "../api/client";
import { DOMAINS_QUERY_KEY, fetchDomains } from "../api/domains";
import {
  INVITES_KEY,
  createInvite,
  fetchInvites,
  revokeInvite,
} from "../api/invites";
import type { Invite, InviteState, MemberLevel, Role } from "../api/model";
import { useAuth } from "../auth/AuthContext";
import { completeServerLink } from "../base";
import {
  DestructiveAction,
  READ_ONLY_REASON,
} from "../components/DestructiveAction";
import {
  BUTTON,
  CONTROL_HEIGHT,
  FIELD,
  readiness,
} from "../components/primitives";
import { useSidebarAnnounces } from "../components/sidebarState";
import { focusAfterRemoval } from "../focusLeft";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { usePageTitle } from "../usePageTitle";
import type { Notice } from "./accounts";
import { problemOf } from "./accounts";
import {
  Answer,
  AnswerRow,
  Labelled,
  NoticeLine,
  PageHeader,
  ShownOnce,
  TableInstant,
} from "./AdminParts";
import { PersonName } from "../components/PersonName";
import { ProblemNotice } from "../components/ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

/** The roles a link may give an account it makes: every one below admin. */
const ROLES: readonly { value: Role; label: string }[] = [
  { value: "viewer", label: "Viewer" },
  { value: "editor", label: "Editor" },
  { value: "none", label: "None (only invited domains)" },
];

/** The levels a link may give in a domain. */
const LEVELS: readonly { value: MemberLevel; label: string }[] = [
  { value: "viewer", label: "Viewer" },
  { value: "editor", label: "Editor" },
  { value: "manager", label: "Manager" },
];

/** Which links the list shows. */
type Show = "current" | "revoked" | "expired";

const PRIMARY = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.primary}`;
const HINT = "text-xs text-slate-500 dark:text-slate-400";

/** A link shown once, and the invite it belongs to. */
interface ShownLink {
  id: number;
  /** Says which link it is beside another one: two can have one label. */
  name: string;
  link: string;
}

export default function AdminInvites() {
  usePageTitle("Invites");
  const queryClient = useQueryClient();
  const { capabilities } = useAuth();
  // The answer to a revoke: under its row when it was refused, above the
  // lists when that row is not on the screen, as after a revoke that was done.
  const [refused, setRefused] = useState<{
    invite: Invite;
    notice: Notice;
  } | null>(null);
  const [revoked, setRevoked] = useState<Notice | null>(null);
  // The links still shown, the newest first. Here and not in the form,
  // because a revoke in the list ends one.
  const [links, setLinks] = useState<ShownLink[]>([]);
  const [show, setShow] = useState<Show>("current");

  const invites = useQuery({ queryKey: INVITES_KEY, queryFn: fetchInvites });
  const refresh = () =>
    refreshAfterWrite(queryClient, { queryKey: INVITES_KEY });

  // A revoked link leaves the list with the buttons that revoked it, so the
  // focus goes to the list's heading instead of falling to the page body.
  const listHeading = useRef<HTMLHeadingElement | null>(null);
  const revoke = useMutation({
    mutationFn: (invite: Invite) => revokeInvite(invite.id).then(() => invite),
    onMutate: () => {
      setRefused(null);
      setRevoked(null);
    },
    onSuccess: (invite) => {
      setRevoked({ kind: "done", text: `Revoked ${inviteName(invite)}.` });
      setLinks((old) => old.filter((one) => one.id !== invite.id));
      focusAfterRemoval(inviteRowId(invite.id), listHeading.current);
      void refresh();
    },
    onError: (error: Error, invite) => {
      setRefused({ invite, notice: problemOf(error) });
    },
  });

  const rows = invites.data?.invites ?? [];
  const shownStates: InviteState[] =
    show === "current" ? ["pending", "used"] : [show];
  const refusedRowShown = rows.some(
    (row) => row.id === refused?.invite.id && shownStates.includes(row.state),
  );
  const signIn = invites.data?.sign_in ?? "local";
  const readOnlyReason = capabilities.readOnly ? READ_ONLY_REASON : undefined;

  function list(state: InviteState, title: string, empty: string) {
    return (
      <InviteList
        title={title}
        empty={invites.error ? null : empty}
        invites={rows.filter((invite) => invite.state === state)}
        revokingId={revoke.isPending ? revoke.variables.id : null}
        refused={refused}
        readOnlyReason={readOnlyReason}
        onRevoke={(invite) => {
          revoke.mutate(invite);
        }}
      />
    );
  }

  return (
    <div className="flex max-w-4xl flex-col gap-6">
      <PageHeader title="Invites">
        Links that let someone join this instance. Each link works once.
      </PageHeader>

      <CreateInvite
        offerLocal={invites.data !== undefined && signIn !== "local"}
        disabledReason={readOnlyReason}
        links={links}
        onMade={(link) => {
          setLinks((old) => [link, ...old]);
        }}
        onDone={(link) => {
          setLinks((old) => old.filter((one) => one !== link));
        }}
        onCreated={() => void refresh()}
      />

      <section aria-labelledby="invites-list" className="flex flex-col gap-4">
        <div className="flex flex-wrap items-end justify-between gap-3">
          <h2
            id="invites-list"
            ref={listHeading}
            tabIndex={-1}
            className="scroll-mt-20 text-section focus:outline-none"
          >
            Invite links
          </h2>
          <Labelled label="Show">
            {(id) => (
              <select
                id={id}
                value={show}
                onChange={(event) => {
                  setShow(event.target.value as Show);
                  // It was about the lists shown before.
                  setRefused(null);
                }}
                className={FIELD}
              >
                <option value="current">Pending and used</option>
                <option value="revoked">Revoked</option>
                <option value="expired">Expired</option>
              </select>
            )}
          </Labelled>
        </div>
        <Answer
          notice={
            refused && !refusedRowShown
              ? {
                  ...refused.notice,
                  text: `${inviteName(refused.invite)}: ${refused.notice.text}`,
                }
              : revoked
          }
        />
        {invites.error && (
          <NoticeLine
            kind="problem"
            text={problemDetail(invites.error)}
            error={invites.error}
          />
        )}
        {invites.isPending ? (
          <p className="text-sm text-muted">Loading...</p>
        ) : invites.data === undefined ? null : show === "current" ? (
          <>
            {list("pending", "Pending", "No pending links.")}
            {list("used", "Used", "No link has been used yet.")}
          </>
        ) : show === "revoked" ? (
          list("revoked", "Revoked", "No revoked links.")
        ) : (
          list("expired", "Expired", "No expired links.")
        )}
      </section>
    </div>
  );
}

/** The name a link goes by: its label, or its number. */
function inviteName(invite: Invite): string {
  return invite.label ? invite.label : `link ${invite.id}`;
}

/** The form that makes an invite link. */
function CreateInvite({
  offerLocal,
  disabledReason,
  links,
  onMade,
  onDone,
  onCreated,
}: {
  offerLocal: boolean;
  disabledReason: string | undefined;
  links: ShownLink[];
  onMade: (link: ShownLink) => void;
  onDone: (link: ShownLink) => void;
  onCreated: () => void;
}) {
  const ids = useId();
  const [role, setRole] = useState<Role>("viewer");
  const [domain, setDomain] = useState("");
  const [level, setLevel] = useState<MemberLevel>("viewer");
  const [label, setLabel] = useState("");
  const [days, setDays] = useState("7");
  const [local, setLocal] = useState(false);
  const domains = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
  });
  // An open sidebar has the alert for the same failure.
  const sidebarAnnounces = useSidebarAnnounces();
  const privateDomains = (domains.data?.domains ?? []).filter(
    (summary) => summary.private,
  );
  const [problem, setProblem] = useState<Notice | null>(null);
  const makeButton = useRef<HTMLButtonElement>(null);
  const create = useMutationOnce({
    // Never retried: a POST that committed and then lost its answer would
    // hold a pending place with a link nobody ever sees.
    retry: false,
    onMutate: () => {
      setProblem(null);
    },
    // The link goes to the page's state and is not returned, so it never
    // sits in the mutation cache.
    mutationFn: async () => {
      const made = await createInvite({
        role,
        domain: domain === "" ? null : domain,
        level: domain === "" ? null : level,
        label: label.trim() === "" ? null : label.trim(),
        expires_in_days: Number(days),
        local_account: offerLocal && local,
      });
      onMade({
        id: made.invite.id,
        name: made.invite.label
          ? `${made.invite.label}, link ${made.invite.id}`
          : inviteName(made.invite),
        link: completeServerLink(made.link, made.relative),
      });
    },
    onSuccess: () => {
      onCreated();
      setLabel("");
      setLocal(false);
    },
    onError: (error: Error) => {
      setProblem(problemOf(error));
    },
  });
  const disabled = disabledReason !== undefined || create.isPending;
  return (
    <section
      aria-labelledby={`${ids}-title`}
      className="flex flex-col gap-3 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <h2 id={`${ids}-title`} className="text-section">
        Make an invite link
      </h2>
      {domains.error && (
        <ProblemNotice
          error={domains.error}
          message="The domains could not be read."
          alert={!sidebarAnnounces}
        />
      )}
      <form
        className="flex flex-col gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          if (disabled) return;
          create.mutate();
        }}
      >
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
          <Labelled label="Role">
            {(id) => (
              <select
                id={id}
                value={role}
                onChange={(event) => {
                  setRole(event.target.value as Role);
                }}
                className={FIELD}
              >
                {ROLES.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            )}
          </Labelled>
          <Labelled label="Domain">
            {(id) => (
              <select
                id={id}
                value={domain}
                onChange={(event) => {
                  setDomain(event.target.value);
                }}
                className={FIELD}
              >
                <option value="">No domain</option>
                {privateDomains.map((summary) => (
                  <option key={summary.name} value={summary.name}>
                    {summary.name}
                  </option>
                ))}
              </select>
            )}
          </Labelled>
          {domain !== "" && (
            <Labelled label={`Level in ${domain}`}>
              {(id) => (
                <select
                  id={id}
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
              )}
            </Labelled>
          )}
          <Labelled label="Label">
            {(id) => (
              <input
                id={id}
                autoComplete="off"
                readOnly={create.isPending}
                value={label}
                placeholder="Who it is for"
                onChange={(event) => {
                  setLabel(event.target.value);
                }}
                className={FIELD}
              />
            )}
          </Labelled>
          <Labelled label="Expires in days">
            {(id) => (
              <input
                id={id}
                type="number"
                min={1}
                max={30}
                required
                readOnly={create.isPending}
                value={days}
                onChange={(event) => {
                  setDays(event.target.value);
                }}
                className={FIELD}
              />
            )}
          </Labelled>
        </div>
        {offerLocal && (
          <div className="flex flex-col gap-0.5 text-sm">
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={local}
                aria-describedby={`${ids}-local`}
                onChange={(event) => {
                  setLocal(event.target.checked);
                }}
              />
              Allow a local account with a password
            </label>
            <span id={`${ids}-local`} className={`pl-6 ${HINT}`}>
              Otherwise the person signs in through the identity provider.
            </span>
          </div>
        )}
        <p className={HINT}>
          Only private domains can be invited into. A link lives 1 to 30 days.
        </p>
        <Answer notice={problem} />
        <div className="flex flex-wrap items-center gap-2">
          <button
            ref={makeButton}
            type="submit"
            {...readiness(disabledReason !== undefined, create.isPending)}
            aria-describedby={
              disabledReason !== undefined ? `${ids}-reason` : undefined
            }
            className={PRIMARY}
          >
            Make link
          </button>
          {disabledReason !== undefined && (
            <span id={`${ids}-reason`} className={HINT}>
              {disabledReason}
            </span>
          )}
        </div>
      </form>
      {links.map((one) => (
        <div key={one.link} className="flex flex-col gap-2">
          <Answer notice={{ kind: "done", text: "Made an invite link." }} />
          <ShownOnce
            label={
              links.length > 1 ? `Invite link (${one.name})` : "Invite link"
            }
            copyLabel="Copy the invite link"
            value={one.link}
            note={
              <p className="text-sm">
                Hand it over yourself. Crystalline sends no mail.
              </p>
            }
            onDone={() => {
              onDone(one);
              makeButton.current?.focus();
            }}
          />
        </div>
      ))}
    </section>
  );
}

/** The row of a link, for the focus when it goes. */
function inviteRowId(id: number): string {
  return `invite-row-${String(id)}`;
}

/** One list of links in one state. */
function InviteList({
  title,
  empty,
  invites,
  revokingId,
  refused,
  readOnlyReason,
  onRevoke,
}: {
  title: string;
  /** Null while the read behind the list failed: then it claims nothing. */
  empty: string | null;
  invites: Invite[];
  /** The link a revoke is running for, so only its row shows it. */
  revokingId: number | null;
  /** The link whose revoke was refused, and what the server said. */
  refused: { invite: Invite; notice: Notice } | null;
  readOnlyReason: string | undefined;
  onRevoke: (invite: Invite) => void;
}) {
  const ids = useId();
  return (
    <section aria-labelledby={`${ids}-title`} className="flex flex-col gap-2">
      <h3 id={`${ids}-title`} className="text-base font-semibold">
        {title}
      </h3>
      {invites.length === 0 ? (
        empty !== null && <p className="text-sm text-muted">{empty}</p>
      ) : (
        <div className="@container relative overflow-x-auto">
          <table className="w-full text-left text-sm">
            <caption className="sr-only">{title} invite links</caption>
            <thead className={HINT}>
              <tr>
                <th scope="col" className="py-1 pr-3 font-normal">
                  Link
                </th>
                <th scope="col" className="py-1 pr-3 font-normal">
                  Gives
                </th>
                <th scope="col" className="py-1 pr-3 font-normal max-sm:hidden">
                  Made by
                </th>
                <th scope="col" className="py-1 pr-3 font-normal">
                  {title === "Used" ? "Used" : "Expires"}
                </th>
                <th scope="col" className="py-1 font-normal">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {invites.map((invite) => (
                <Fragment key={invite.id}>
                  <tr
                    id={inviteRowId(invite.id)}
                    className="border-t border-slate-200 align-top dark:border-slate-800"
                  >
                    <td className="min-w-24 py-2 pr-3 wrap-anywhere">
                      {inviteName(invite)}
                      {/* On a phone, instead of the column. */}
                      <span className={`block sm:hidden ${HINT}`}>
                        by{" "}
                        <PersonName
                          login={invite.created_by}
                          display={invite.created_by_display}
                          withLogin
                        />
                      </span>
                    </td>
                    <td className="py-2 pr-3 wrap-anywhere">
                      Role {invite.role}
                      {invite.domain && (
                        <span className="block">
                          {invite.level ?? "viewer"} in {invite.domain}
                        </span>
                      )}
                      {invite.local_account && (
                        <span className={`block ${HINT}`}>Local account</span>
                      )}
                    </td>
                    <td className="min-w-16 py-2 pr-3 wrap-anywhere max-sm:hidden">
                      <PersonName
                        login={invite.created_by}
                        display={invite.created_by_display}
                        withLogin
                      />
                    </td>
                    <td className="py-2 pr-3">
                      {invite.state === "used" ? (
                        <>
                          {invite.used_at && (
                            <TableInstant value={invite.used_at} />
                          )}
                          {invite.used_by && (
                            <span className="block wrap-anywhere">
                              by{" "}
                              <PersonName
                                login={invite.used_by}
                                display={invite.used_by_display}
                                withLogin
                              />
                            </span>
                          )}
                        </>
                      ) : (
                        <TableInstant value={invite.expires_at} />
                      )}
                    </td>
                    <td className="py-2">
                      {invite.state === "pending" && (
                        <DestructiveAction
                          label="Revoke"
                          ariaLabel={
                            invite.label
                              ? `Revoke ${invite.label} (link ${invite.id})`
                              : `Revoke link ${invite.id}`
                          }
                          confirmLabel="Confirm revoke"
                          confirmAriaLabel={`Confirm revoke of link ${invite.id}`}
                          pending={revokingId === invite.id}
                          disabledReason={readOnlyReason}
                          onConfirm={() => {
                            onRevoke(invite);
                          }}
                        />
                      )}
                    </td>
                  </tr>
                  {refused?.invite.id === invite.id && (
                    <AnswerRow notice={refused.notice} columns={5} />
                  )}
                </Fragment>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}
