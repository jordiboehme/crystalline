/**
 * Your own profile: two cards, both about what this account is trusted to act
 * as elsewhere. GitHub identity is the account your shared work is opened
 * under; Agent access is the tokens an agent authenticates the daemon with,
 * acting as you. Both promise the same thing about a secret in transit: the
 * screen never shows it back after it is sent or issued.
 *
 * The GitHub half is the personal counterpart of the settings screen next
 * door. That one manages the MACHINE's credential and only an admin opens it;
 * this one manages the caller's own, and everybody who can share has one - the
 * account sharing acts as is a fact about a person rather than about the
 * instance. A pasted personal access token is held in a field of that card
 * until the server takes it, in one place and no other (see the mutation
 * below, which deliberately takes no variables), and no answer on that surface
 * echoes token material back. Its device flow finishes somewhere else, so that
 * card polls while one is running and stops the moment it is not: the
 * identity route is the flow's own poll, and asking it on a timer forever
 * would be a request every three seconds for a screen that is simply open.
 *
 * The MCP half is the opposite direction: the server hands the secret to the
 * card, exactly once, on issue and on rotate. See {@link AgentAccessCard} for
 * where that secret lives and how it leaves.
 *
 * A third card appears only on an instance with single sign-on configured, or
 * on an account that already holds an identity: the provider identity this
 * account signs in with. It is the one card whose primary action leaves the
 * app - linking is a whole sign-on against the provider, because nothing short
 * of one proves the identity is the caller's - and the one whose refusal is
 * load bearing: an account with no password cannot give up its last identity,
 * since that would leave an account nobody can sign in to. The server owns
 * that rule and says so in its own words, which name the command that gives
 * the account a password first.
 *
 * Above the cards, under the name, {@link DisplayNameForm}: the one thing
 * about the account itself a person may change here, their display name. Role
 * and the rest stay with an admin. A sign-in provider sets the name only when
 * it creates the account, so a name changed here is kept.
 *
 * A fourth card, {@link OauthGrantsCard}, sits directly under the agent
 * access one: the clients this account connected through OAuth rather than
 * through a pasted token - a hosted client like Claude, or a local agent that
 * ran the loopback flow. It is the opposite direction of both cards above it,
 * connection-wise: nothing here is issued or pasted, only listed and revoked,
 * because a grant is minted by the authorization code flow at `/authorize`,
 * never by this screen.
 */

import { focusLeft, rowHadFocus } from "../focusLeft";
import { usePageTitle } from "../usePageTitle";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Fragment, useEffect, useId, useRef, useState } from "react";
import { Navigate, useLocation, useSearchParams } from "react-router";

import {
  MY_GITHUB_IDENTITY_KEY,
  MY_GITHUB_LINK_KEY,
  connectMyGithubIdentityToken,
  disconnectMyGithubIdentity,
  fetchMyGithubIdentity,
  fetchMyGithubLink,
  startMyGithubIdentityDevice,
  startMyGithubLink,
  unlinkMyGithubLink,
} from "../api/admin";
import type { GithubIdentity, GithubLink, GithubPending } from "../api/admin";
import { ApiProblem, problemDetail } from "../api/client";
import {
  MCP_TOKENS_KEY,
  fetchMcpTokens,
  issueMcpToken,
  revokeMcpToken,
  rotateMcpToken,
} from "../api/mcpTokens";
import type {
  IdentityLink,
  IssuedMcpToken,
  McpTokenInfo,
  MeResponse,
  OauthGrantInfo,
  User,
} from "../api/model";
import {
  OAUTH_GRANTS_KEY,
  fetchOauthGrants,
  revokeOauthGrant,
} from "../api/oauth";
import {
  IDENTITY_LINKS_KEY,
  PROVIDERS_KEY,
  fetchIdentityLinks,
  fetchProviders,
  startSsoLink,
  unlinkIdentity,
} from "../api/sso";
import { USERS_QUERY_KEY, patchMyProfile } from "../api/users";
import { useAuth } from "../auth/AuthContext";
import { ME_QUERY_KEY } from "../auth/keys";
import type { FromLocation } from "../auth/RequireAuth";
import { navigateTo } from "../base";
import {
  BUTTON,
  CONTROL_HEIGHT,
  FIELD,
  FOCUS_RING,
  waiting,
} from "../components/primitives";
import { DestructiveAction } from "../components/DestructiveAction";
import { formatDay } from "../format";
import { useQuestion } from "../useQuestion";
import {
  Answer,
  AnswerRow,
  NoticeLine,
  RowBelow,
  ShownOnce,
} from "./AdminParts";
import NotFound from "./NotFound";
import type { Notice } from "./accounts";
import { problemOf } from "./accounts";
import { grantEndedText } from "./grantEnded";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { personLabel } from "../people";
import { ProblemNotice } from "../components/ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";

/** How often the identity is asked again while a device flow is running. */
const POLL_MS = 3000;

/** The rows of the two lists, for the focus when one goes. */
function identityRowId(issuer: string): string {
  return `identity-row-${issuer}`;
}
function grantRowId(id: number): string {
  return `grant-row-${String(id)}`;
}

/** The card's one primary: the way in most people will take. */
const CONNECT_BUTTON = `${CONTROL_HEIGHT} ${BUTTON.primary}`;

const SECONDARY_BUTTON = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.secondary}`;

const DANGER_BUTTON = `${CONTROL_HEIGHT} whitespace-nowrap ${BUTTON.destructive}`;

/** A cell on the line of its row's buttons, higher when its text wraps. */
const CELL = "flex min-h-8 items-center";
/** A name in such a cell: it breaks anywhere, but keeps a readable width. */
const NAME_CELL = `${CELL} min-w-20 wrap-anywhere sm:min-w-28`;
const DATE_CELL = `${CELL} whitespace-nowrap`;

const MUTED = "text-sm text-slate-500 dark:text-slate-400";

export default function Profile() {
  const { user, lastAccount, capabilities } = useAuth();
  const location = useLocation();
  usePageTitle(user ? "Profile" : null);
  // A profile is an account's, and an anonymous session has none. The address
  // then says exactly as much as a mistyped one does. The one exception is a
  // GitHub link coming back to a browser that lost its session: on an
  // instance with anonymous viewing that browser is not sent to the sign-in
  // by the gate, so it is sent here, and comes back to the profile after.
  if (!user) {
    if (new URLSearchParams(location.search).has("github_error")) {
      const state: FromLocation = {
        from: {
          pathname: location.pathname,
          search: location.search,
          hash: location.hash,
          ...(lastAccount === null ? {} : { account: lastAccount }),
        },
      };
      return <Navigate to="/login" replace state={state} />;
    }
    return <NotFound />;
  }

  return (
    <div className="mx-auto flex w-full max-w-3xl flex-col gap-6">
      <header>
        <h1 className="text-display">{user.display}</h1>
        <p className={`mt-1 ${MUTED}`}>
          {`${user.name} (${capabilities.role === "none" ? "no role on this instance" : String(capabilities.role)})`}
        </p>
        {!capabilities.readOnly && <DisplayNameForm user={user} />}
      </header>
      <GithubIdentityCard />
      <SsoIdentityCard user={user} />
      <AgentAccessCard />
      <OauthGrantsCard />
    </div>
  );
}

/**
 * Your own display name, changed through `PATCH /me`: the field starts at the
 * name the app shows, and Save sends it. Blank is allowed and resets the name
 * to the login name, as on the Users screen; the server trims it and refuses
 * one that is too long or holds an invisible character, and that refusal is
 * shown in its own words. On success the account the probe holds is replaced
 * at once, so every place that prints the name (the heading above, the
 * identity menu) shows the new one without a reload, and the probe and the
 * user list are read again behind it.
 *
 * Not drawn on a read-only instance: the server refuses the change there, as
 * it refuses an admin's.
 */
function DisplayNameForm({ user }: { user: User }) {
  const queryClient = useQueryClient();
  const fieldId = useId();
  const [display, setDisplay] = useState(user.display);
  const [notice, setNotice] = useState<Notice | null>(null);

  const save = useMutationOnce({
    mutationFn: (next: string) => patchMyProfile({ display: next }),
    onSuccess: (saved) => {
      queryClient.setQueryData<MeResponse>(ME_QUERY_KEY, (me) =>
        me ? { ...me, user: saved } : me,
      );
      setDisplay(saved.display);
      setNotice({ kind: "done", text: "Your display name is saved." });
      void refreshAfterWrite(queryClient, { queryKey: ME_QUERY_KEY });
      void refreshAfterWrite(queryClient, { queryKey: USERS_QUERY_KEY });
    },
    onError: (error: Error) => {
      setNotice(problemOf(error));
    },
  });

  return (
    <div className="mt-4 flex flex-col gap-2">
      <form
        className="flex flex-wrap items-end gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          if (save.isPending || display === user.display) return;
          setNotice(null);
          save.mutate(display);
        }}
      >
        <div className="flex max-w-full flex-col gap-1">
          <label
            htmlFor={fieldId}
            className="text-xs text-slate-500 dark:text-slate-400"
          >
            Display name
          </label>
          <input
            id={fieldId}
            autoComplete="name"
            placeholder={user.name}
            readOnly={save.isPending}
            value={display}
            onChange={(event) => {
              setDisplay(event.target.value);
            }}
            className={`w-64 max-w-full ${FIELD}`}
          />
        </div>
        <button
          type="submit"
          aria-label="Save display name"
          // Not `disabled`: after a save there is nothing to save, and the
          // focus stays on the button.
          aria-disabled={display === user.display || save.isPending}
          className={SECONDARY_BUTTON}
        >
          Save
        </button>
      </form>
      <p className={MUTED}>
        Shown to others instead of your login name. Leave it empty to use{" "}
        {user.name}.
      </p>
      <Answer notice={notice} />
    </div>
  );
}

/**
 * The GitHub identity this account shares as.
 *
 * Two cards in one frame, picked by whether this instance has a GitHub App.
 * The link read answers that for every account (the settings read that names
 * the App is admin only), and while it is in flight nothing is drawn below the
 * heading: offering the older ways in for a moment and then swapping them out
 * would be a door that moves under the pointer. A read that fails, from an
 * older server or otherwise, is taken as no App, which is the card this
 * screen always had.
 *
 * With an App, {@link GithubLinkPanel}: every account may link, viewers too,
 * because the link is who the person is at GitHub rather than a right to
 * share. Without one, {@link IdentityPanel}, gated on the role rather than on
 * `canWrite`, which folds in whether the instance takes writes at all: a
 * read-only instance still has an identity to show, it simply refuses every
 * verb that would change one, and those are left out below instead of the
 * whole card. A viewer is the other case and is a different sentence: the
 * server refuses them that route, so the card does not go and ask - it says
 * why there is nothing here for them.
 */
/**
 * What the card says, which follows whose name a proposal really carries. A
 * reader who may not share is told only why the link is there; an older server
 * names no mode and gets today's text.
 */
function identityCardText(
  appConfigured: boolean,
  sharer: boolean,
  mode: string | null,
): string {
  if (appConfigured) {
    if (!sharer) {
      return "Link your GitHub account once so this instance knows who you are there.";
    }
    return mode === "instance"
      ? "This instance opens proposals with its GitHub App. Link your GitHub account so your commits carry your name."
      : "The GitHub account your shared work is opened under. Link it once, and what you share from this instance carries your GitHub name.";
  }
  return mode === "instance"
    ? "Shares from this instance use its own GitHub credential. Your GitHub identity is used only if an admin turns on personal sharing."
    : "The account your shared work is opened under. Proposals you share from this instance carry your GitHub name, so it needs write access to the repositories your team domains track.";
}

function GithubIdentityCard() {
  const { capabilities } = useAuth();
  const sharer =
    capabilities.role === "editor" || capabilities.role === "admin";

  const link = useQuery({
    queryKey: MY_GITHUB_LINK_KEY,
    queryFn: fetchMyGithubLink,
    retry: false,
    // Only while a device flow started from the command line waits.
    refetchInterval: (query) => (query.state.data?.pending ? POLL_MS : false),
  });
  const app = link.data?.appConfigured === true ? link.data : null;

  // The callback's landing, read once and taken out of the address here, so
  // it is said whichever card shows: a link read that failed still lands the
  // person on a sentence, and a reload does not say it again.
  const [params, setParams] = useSearchParams();
  const [landing] = useState<Notice | null>(() => landingNotice(params));
  useEffect(() => {
    if (params.has("github") || params.has("github_error")) {
      const rest = new URLSearchParams(params);
      rest.delete("github");
      rest.delete("github_error");
      setParams(rest, { replace: true });
    }
  }, [params, setParams]);

  return (
    <section
      aria-labelledby="github-identity"
      className="flex flex-col gap-4 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <div>
        <h2 id="github-identity" className="text-section">
          GitHub identity
        </h2>
        <p className={`mt-1 ${MUTED}`}>
          {identityCardText(
            app !== null,
            sharer,
            link.data?.shareIdentity ?? null,
          )}
        </p>
      </div>
      {landing && <NoticeLine {...landing} />}
      {link.isPending ? (
        <p className={MUTED}>Reading your GitHub identity</p>
      ) : app ? (
        <GithubLinkPanel link={app} sharer={sharer} stale={link.error} />
      ) : link.error ? (
        // Whether there is an App is unknown, so nothing is offered.
        <ProblemNotice
          error={link.error}
          message="Your GitHub identity could not be read."
        />
      ) : sharer ? (
        <IdentityPanel />
      ) : (
        <p className={MUTED}>Sharing is not available for your role.</p>
      )}
    </section>
  );
}

/** What the link callback's landing says, by the code it sent the browser back with. */
const LINK_ERRORS: Record<string, string> = {
  id_taken:
    "This GitHub account is already linked to another Crystalline account. An admin can unlink it there.",
  state:
    "This GitHub link could not be matched to a link you started, or it took too long. Connect again.",
  session:
    "You were signed out before GitHub sent you back, so nothing was linked. Connect again.",
  denied: "You cancelled at GitHub, so nothing was linked.",
  failed:
    "Your GitHub account could not be linked. Try again, or ask an admin to check the GitHub App.",
};

/**
 * What a person who is not an admin learns when a link cannot start because
 * of the GitHub App's setup, by the `reason` the refusal carries. The words
 * name no command and no setting; an admin gets the server's sentence, which
 * names both. The page an agent's link opens says the same: keep in step with
 * `setup_sentence` in `crates/rest/src/github_link.rs`.
 */
const START_REASONS: Record<string, string> = {
  no_client_secret:
    "The GitHub App on this instance has no client secret yet, so it cannot link accounts. Ask an admin to add it.",
  no_public_url:
    "This instance does not know its public address yet, so GitHub cannot send you back. Ask an admin to set it.",
  app_unusable:
    "The GitHub App on this instance is set up but cannot be used right now. Ask an admin to check its settings.",
  keychain:
    "This instance cannot read the GitHub App's stored keys right now. Ask an admin to check the server.",
  no_app: "This instance has no GitHub App yet. Ask an admin to set one up.",
};

/** What a non-admin reads when the start's refusal has no reason this app knows. */
const START_FALLBACK = "Ask an admin to check the GitHub App.";

/** The non-admin sentence for a setup refusal of the link's start. */
function startRefusal(problem: ApiProblem): string {
  const reason = problem.extensions.reason;
  const text =
    typeof reason === "string" && Object.hasOwn(START_REASONS, reason)
      ? START_REASONS[reason]
      : undefined;
  return text ?? START_FALLBACK;
}

/** The landing's notice, read once from the address the callback sent. */
function landingNotice(params: URLSearchParams): Notice | null {
  const code = params.get("github_error");
  if (code !== null) {
    // Own keys only: the code comes from the address, and a name such as
    // `constructor` must not reach the object's prototype.
    const known = Object.hasOwn(LINK_ERRORS, code) ? LINK_ERRORS[code] : null;
    return { kind: "problem", text: known ?? LINK_ERRORS.failed ?? "" };
  }
  if (params.get("github") === "linked") {
    return { kind: "done", text: "Your GitHub account is linked." };
  }
  return null;
}

/**
 * The link through the instance's GitHub App: connect, see who you are
 * linked to, unlink.
 *
 * Connecting is a POST and then a whole-page navigation, for the reason the
 * SSO card gives: the POST records server side that this session started the
 * link (under the CSRF check), and only a real navigation can carry somebody
 * to GitHub's consent page and back. GitHub sends the browser back to the
 * callback, which lands here with `github=linked` or `github_error=<code>`;
 * that is read once into the notice and then taken out of the address, so a
 * reload does not say it again.
 */
function GithubLinkPanel({
  link,
  sharer,
  stale,
}: {
  link: GithubLink;
  sharer: boolean;
  /** Why the last read failed, or null. After a failure what shows is from
   *  before, and nothing is offered. */
  stale: Error | null;
}) {
  const { capabilities } = useAuth();
  const queryClient = useQueryClient();
  const [notice, setNotice] = useState<Notice | null>(null);

  /*
    An older sign-in (an OAuth token from before the App) keeps working for
    shares until the person links (ruling R11), so it is shown here with a
    way to forget it. Only before a link: once linked, the personal slot
    holds the App's own token, and forgetting it is what Unlink does.
  */
  const older = useQuery({
    queryKey: MY_GITHUB_IDENTITY_KEY,
    queryFn: fetchMyGithubIdentity,
    enabled: sharer && !link.linked,
    retry: false,
  });
  const forget = useMutationOnce({
    retry: false,
    mutationFn: disconnectMyGithubIdentity,
    onMutate: () => {
      setNotice(null);
    },
    onSuccess: (gone) => {
      setNotice(
        gone.warning === null
          ? {
              kind: "done",
              text: "The older sign-in is forgotten.",
              takesFocus: true,
            }
          : { kind: "problem", text: gone.warning, takesFocus: true },
      );
      void refreshAfterWrite(queryClient, { queryKey: MY_GITHUB_IDENTITY_KEY });
      void refreshAfterWrite(queryClient, { queryKey: MY_GITHUB_LINK_KEY });
    },
    onError: (error: Error) => {
      setNotice(problemOf(error));
    },
  });
  const olderSignIn = sharer && !link.linked && older.data?.connected === true;
  const olderLogin = older.data?.login ?? null;

  const connect = useMutationOnce({
    // Never retried: each start mints a state, and a second one would leave
    // a link nobody finishes taking up a slot.
    retry: false,
    mutationFn: startMyGithubLink,
    onSuccess: (authorizeUrl) => {
      navigateTo(authorizeUrl);
    },
    onError: (error: Error) => {
      // A refusal with a `reason`, or a 409 or 422, is the App's setup (no
      // App, no public url, no client secret, an App that cannot be used,
      // a keychain that cannot be read), and the server's sentence names the
      // admin command that fixes it. An admin gets those words; anyone else
      // gets the cause in plain words, read from the `reason`, and who to
      // ask. An App that cannot be used answers 500, so the `reason` alone
      // decides there.
      const setup =
        error instanceof ApiProblem &&
        (error.status === 409 ||
          error.status === 422 ||
          typeof error.extensions.reason === "string");
      setNotice({
        kind: "problem",
        text:
          setup && capabilities.role !== "admin"
            ? startRefusal(error)
            : problemDetail(error),
        error,
      });
    },
  });

  const unlink = useMutationOnce({
    retry: false,
    mutationFn: unlinkMyGithubLink,
    onMutate: () => {
      setNotice(null);
    },
    onSuccess: (warning) => {
      // The unlink happened here either way; a warning means the token may
      // still work at GitHub, and the person is the one who can revoke it.
      setNotice(
        warning === null
          ? {
              kind: "done",
              text: "Your GitHub account is unlinked.",
              takesFocus: true,
            }
          : { kind: "problem", text: warning, takesFocus: true },
      );
      void refreshAfterWrite(queryClient, { queryKey: MY_GITHUB_LINK_KEY });
      // The share dialog reads the personal identity, and the unlink took
      // its token away.
      void refreshAfterWrite(queryClient, { queryKey: MY_GITHUB_IDENTITY_KEY });
    },
    onError: (error: Error) => {
      setNotice(problemOf(error));
    },
  });

  const unlinkText = useId();
  const forgetText = useId();
  const failure = link.pending === null ? link.error : null;
  const expired = link.linked && !link.tokenLive;

  return (
    <>
      {failure !== null && <NoticeLine kind="problem" text={failure} />}

      {stale !== null && (
        <NoticeLine
          kind="problem"
          text="Your GitHub identity could not be read."
          error={stale}
        />
      )}

      {link.linked ? (
        <div className="flex flex-col gap-1">
          <p className="text-sm">
            {link.login === null
              ? "Linked to a GitHub account"
              : `Linked to @${link.login}`}
          </p>
          {link.linkedAt !== null && (
            <p className={MUTED}>{`Linked on ${formatDay(link.linkedAt)}`}</p>
          )}
        </div>
      ) : (
        stale === null && <p className="text-sm">Not linked</p>
      )}
      {expired && (
        <p className="text-sm text-amber-800 dark:text-amber-200">
          GitHub access expired. Connect again to share as yourself.
        </p>
      )}

      {capabilities.readOnly ? (
        <p className={MUTED}>
          This instance is read only, so nothing here can be linked or unlinked.
        </p>
      ) : (
        <>
          {link.pending !== null && <DeviceFlow pending={link.pending} />}
          <div className="flex flex-wrap items-center gap-3">
            {(!link.linked || expired) &&
              link.pending === null &&
              stale === null && (
                <button
                  type="button"
                  {...waiting(connect.isPending)}
                  onClick={() => {
                    if (connect.isPending) return;
                    connect.mutate();
                  }}
                  className={CONNECT_BUTTON}
                >
                  Connect GitHub
                </button>
              )}
            {link.linked && (
              <DestructiveAction
                label="Unlink GitHub"
                confirmLabel="Confirm unlink"
                confirmAriaLabel="Confirm unlink of GitHub"
                confirmDescribedBy={unlinkText}
                pending={unlink.isPending}
                details={
                  <p id={unlinkText} className="text-sm">
                    Until you link again, your shared work cannot carry your
                    GitHub name, and you have no access that comes from your
                    GitHub account.
                  </p>
                }
                onConfirm={() => {
                  unlink.mutate();
                }}
              />
            )}
          </div>
          {olderSignIn && (
            <div className="flex flex-wrap items-center gap-3 border-t border-slate-200 pt-4 dark:border-slate-800">
              <span className="text-sm">
                {olderLogin === null
                  ? "You still have an older GitHub sign-in."
                  : `You still have an older GitHub sign-in as @${olderLogin}.`}
              </span>
              <DestructiveAction
                label="Forget it"
                confirmLabel="Confirm forget"
                confirmAriaLabel="Confirm forget of the older GitHub sign-in"
                confirmDescribedBy={forgetText}
                pending={forget.isPending}
                details={
                  <p id={forgetText} className="text-sm">
                    {link.shareIdentity === "instance"
                      ? "Shares from this instance do not use this sign-in, so nothing changes for them."
                      : "Your shares go out with this sign-in. Without it you cannot share until you connect GitHub."}
                  </p>
                }
                onConfirm={() => {
                  forget.mutate();
                }}
              />
            </div>
          )}
        </>
      )}
      <Answer notice={notice} />
    </>
  );
}

/**
 * The single sign-on identity this account signs in with.
 *
 * Absent entirely when there is nothing to say - no provider configured and no
 * link held - because a card explaining a feature this instance does not have
 * is noise on the one screen that is about this account. An account that still
 * holds a link from a provider an operator has since turned off keeps the card,
 * so the link is visible and can be given up.
 *
 * Linking starts with a POST and ends with a navigation, which is why it is a
 * button rather than a plain link: the POST is what records, server side, that
 * this journey is linking an identity to THIS account rather than signing
 * somebody in, and it is under the CSRF check like every other POST. Only what
 * comes back from it is navigated to, with the whole page: a fetch would follow
 * the redirect to the provider in the background and land nowhere anybody can
 * type a password into. The journey ends on the home screen rather than here,
 * because the callback is the ordinary sign-in path and mints a session the
 * same way.
 */
function SsoIdentityCard({ user }: { user: User }) {
  const queryClient = useQueryClient();
  const unlinkText = useId();
  const [notice, setNotice] = useState<Notice | null>(null);

  const providers = useQuery({
    queryKey: PROVIDERS_KEY,
    queryFn: fetchProviders,
    retry: false,
  });
  const identities = useQuery({
    queryKey: IDENTITY_LINKS_KEY,
    queryFn: fetchIdentityLinks,
  });

  const unlink = useMutationOnce({
    mutationFn: (issuer: string) => unlinkIdentity(issuer),
    onMutate: () => {
      setNotice(null);
    },
    onSuccess: (_void, issuer) => {
      setNotice({
        kind: "done",
        text: "The identity is unlinked.",
        takesFocus: rowHadFocus(identityRowId(issuer)),
      });
      void refreshAfterWrite(queryClient, { queryKey: IDENTITY_LINKS_KEY });
    },
    onError: (error: Error) => {
      // Including the refusal that keeps an account reachable, whose words
      // name `crystalline users passwd`. A house message pasted over it would
      // leave somebody stuck with no idea what to do next.
      setNotice(problemOf(error));
    },
  });

  const link = useMutationOnce({
    // Never retried: the POST records a pending link server side, and a second
    // one would leave a journey nobody finishes taking up a slot.
    retry: false,
    mutationFn: startSsoLink,
    onSuccess: (started) => {
      // The whole page leaves for the provider. Not a fetch: what follows is a
      // redirect out and a redirect back, and only a real navigation can carry
      // somebody to a password field.
      navigateTo(started.location);
    },
    onError: (error: Error) => {
      setNotice(problemOf(error));
    },
  });

  const links = identities.data?.links ?? [];
  const configured = providers.data?.oidc.enabled === true;
  const providerName = providers.data?.oidc.name ?? "single sign-on";
  // A read that has not landed is not an account with nothing linked, and a
  // read that FAILED is not one either: saying "no provider identity linked"
  // to a person whose account signs in through one would be the opposite of
  // the truth, and it would offer them a link button they must not press. So
  // the card waits for the answer and shows the failure when there is one.
  const unknown = identities.isPending || identities.isError;
  // An answer keeps the card: unlinking the last identity of a provider that
  // was turned off would otherwise take the card and its answer away.
  if (!configured && notice === null && (unknown || links.length === 0)) {
    return null;
  }
  // One identity per provider is the rule, so a configured provider this
  // account has not linked yet is exactly the case the link button is for.
  const canLink = configured && !unknown && links.length === 0;
  const hasPassword = identities.data?.has_password !== false;
  // The server refuses to unlink this one, and says so in its own words.
  const onlyWayIn = !hasPassword && links.length === 1;

  return (
    <section
      aria-labelledby="sso-identity"
      className="flex flex-col gap-4 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <div>
        <h2 id="sso-identity" className="text-section">
          SSO identity
        </h2>
        <p className={`mt-1 ${MUTED}`}>
          The provider identity you sign in with. Linking one is deliberate:
          nobody is ever put into this account because an address happened to
          match.
        </p>
      </div>

      {identities.isError && (
        <ProblemNotice
          error={identities.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {unknown ? (
        <p className={MUTED}>
          {identities.isPending
            ? "Reading your provider identities"
            : "This account's provider identities could not be read."}
        </p>
      ) : links.length > 0 ? (
        <ul className="flex flex-col gap-2">
          {links.map((link: IdentityLink, at) => (
            <li
              key={link.issuer}
              id={identityRowId(link.issuer)}
              className="flex flex-wrap items-center justify-between gap-3 rounded border border-slate-200 px-3 py-2 dark:border-slate-800"
            >
              <div className="min-w-0">
                <p className="text-sm wrap-anywhere text-slate-900 dark:text-slate-100">
                  {link.issuer}
                </p>
                <p
                  className={MUTED}
                  title={
                    linkedByAccount(link, user.name)
                      ? link.linked_by
                      : undefined
                  }
                >
                  {linkedByLine(link, user.name)} on {formatDay(link.linked_at)}
                </p>
              </div>
              <DestructiveAction
                label="Unlink"
                ariaLabel={`Unlink ${link.issuer}`}
                confirmLabel="Confirm unlink"
                confirmAriaLabel={`Confirm unlink of ${link.issuer}`}
                confirmDescribedBy={`${unlinkText}-${String(at)}`}
                pending={unlink.isPending}
                details={
                  <p id={`${unlinkText}-${String(at)}`} className="text-sm">
                    {onlyWayIn
                      ? "This identity is your only way in. The server refuses to unlink it while the account has no password."
                      : hasPassword
                        ? "This identity no longer signs you in to this account. Sign in with your password then."
                        : "This identity no longer signs you in to this account. The account has no password, so make sure that another identity in this list still works."}
                  </p>
                }
                onConfirm={() => {
                  unlink.mutate(link.issuer);
                }}
              />
            </li>
          ))}
        </ul>
      ) : (
        <p className={MUTED}>
          This account has no provider identity linked, so it signs in with its
          password.
        </p>
      )}

      {canLink && (
        <div>
          <button
            type="button"
            {...waiting(link.isPending)}
            onClick={() => {
              if (link.isPending) return;
              link.mutate();
            }}
            className={CONNECT_BUTTON}
          >
            Link {providerName}
          </button>
        </div>
      )}
      {onlyWayIn && (
        <p className={MUTED}>
          This account has no password, so this identity is its only way in.
          Giving it up is refused until an administrator sets a password with{" "}
          <code>crystalline users passwd</code>.
        </p>
      )}
      <Answer notice={notice} />
    </section>
  );
}

/**
 * Who made one link, in words rather than in the stored marker.
 *
 * Three markers are known - a first sign-on, the command line, and the account
 * doing it itself - and anything else is shown as itself rather than folded
 * into one of them: a fourth writer would otherwise be rendered as a sentence
 * that is not true.
 */
function linkedByLine(link: IdentityLink, self: string): string {
  if (link.linked_by === "jit") {
    return "Linked when this account was created by a first sign-on";
  }
  if (link.linked_by === "cli") {
    return "Linked by an administrator";
  }
  if (link.linked_by === self) {
    return "Linked from this profile";
  }
  return `Linked by ${personLabel(link.linked_by, link.linked_by_display)}`;
}

/** Whether `linkedByLine` names another account, whose login the tooltip shows. */
function linkedByAccount(link: IdentityLink, self: string): boolean {
  return (
    link.linked_by !== "jit" &&
    link.linked_by !== "cli" &&
    link.linked_by !== self
  );
}

/** The card proper, for a session that may have an identity of its own. */
function IdentityPanel() {
  const { capabilities } = useAuth();
  const queryClient = useQueryClient();
  const tokenField = useId();
  const [token, setToken] = useState("");
  const [notice, setNotice] = useState<Notice | null>(null);

  const identity = useQuery({
    queryKey: MY_GITHUB_IDENTITY_KEY,
    queryFn: fetchMyGithubIdentity,
    // Only while something is running. The flow ends in another window, so
    // there is no event to wait for - and no reason to ask once it has. The
    // read itself reaches nothing but this instance's own credential store, so
    // it needs none of the freshness ceremony a live origin probe does.
    refetchInterval: (query) => (query.state.data?.pending ? POLL_MS : false),
  });

  const invalidate = () =>
    refreshAfterWrite(queryClient, { queryKey: MY_GITHUB_IDENTITY_KEY });

  const connect = useMutationOnce({
    mutationFn: startMyGithubIdentityDevice,
    onSuccess: () => {
      setNotice(null);
      void invalidate();
    },
    onError: (error: Error) => {
      // Including the one refusal that is nobody's mistake: there is one
      // sign-in slot per instance, and somebody else is in it. The server says
      // so in its own words, and waiting is the whole of the fix.
      setNotice(problemOf(error));
    },
  });

  const withToken = useMutationOnce({
    /*
      A closure over the field rather than the token passed to `mutate`, for
      the reason the settings screen spells out: what is passed to `mutate`
      becomes the mutation's `variables`, and query-core writes those into
      mutation state and never clears them. Taking no variables at all means
      there is nothing to leave behind.
    */
    mutationFn: () => connectMyGithubIdentityToken(token),
    onSuccess: () => {
      // Only now: a token the server refused is a token whose owner is about
      // to paste a corrected one, and clearing the field would make the fix
      // start from nothing.
      setToken("");
      setNotice({ kind: "done", text: "Your token is stored." });
      void invalidate();
    },
    onError: (error: Error) => {
      setNotice(problemOf(error));
    },
  });

  const forget = useMutationOnce({
    mutationFn: disconnectMyGithubIdentity,
    onSuccess: (gone) => {
      // A warning means the disconnect unlinked through the GitHub App and
      // GitHub could not revoke the token: the server's words say what to do.
      setNotice(
        gone.warning === null
          ? {
              kind: "done",
              text: "Your credential is gone. Sharing needs one, so connect again before you share.",
            }
          : { kind: "problem", text: gone.warning },
      );
      void invalidate();
    },
    onError: (error: Error) => {
      setNotice(problemOf(error));
    },
  });

  const connection = identity.data ?? null;
  const pending = connection?.pending ?? null;
  /*
    A failure the server reports once, said out loud - unless a flow is running
    right now. The connect answer can carry an EARLIER flow's failure beside
    the fresh pending block, and putting a sentence about the last attempt over
    the code somebody is about to type would be the card contradicting itself.
  */
  const failure = pending === null ? (connection?.error ?? null) : null;
  // Nothing to connect while the identity is unknown.
  const offerConnect = identity.data !== undefined && !identity.error;

  return (
    <>
      <Answer notice={notice} />

      {identity.error && (
        <ProblemNotice
          error={identity.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {identity.isPending ? (
        <p className={MUTED}>Reading your GitHub identity</p>
      ) : (
        (!identity.error || connection?.connected === true) && (
          <Standing identity={connection} />
        )
      )}

      {/*
        The server's own sentence about the attempt that just ended. It arrives
        once and is cleared on the read that carried it, so it is shown as it
        was said rather than restated.
      */}
      {failure !== null && (
        <ProblemNotice
          error={failure}
          className="rounded border border-red-300 bg-red-50 px-3 py-2 text-sm text-red-800 dark:border-red-900 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {capabilities.readOnly ? (
        // Every verb below is refused on a read-only instance, so none of them
        // is drawn: the app offers no door that will not open.
        <p className={MUTED}>
          This instance is read only, so nothing here can be connected or
          disconnected.
        </p>
      ) : (
        <>
          {/*
              A failed poll keeps what was read: the code somebody is typing
              stays, and so does Disconnect. Only the offers to connect need
              an answer that stands.
            */}
          {pending !== null && <DeviceFlow pending={pending} />}
          {pending === null && offerConnect && (
            <div className="flex flex-wrap items-center gap-3">
              <button
                type="button"
                {...waiting(connect.isPending)}
                onClick={() => {
                  if (connect.isPending) return;
                  connect.mutate();
                }}
                className={
                  connection?.connected === true
                    ? SECONDARY_BUTTON
                    : CONNECT_BUTTON
                }
              >
                Connect with GitHub
              </button>
              <span className={MUTED}>
                Signs in through a browser, with a short code.
              </span>
            </div>
          )}

          {connection?.connected === true && (
            <Disconnect
              pending={forget.isPending}
              onDisconnect={() => {
                forget.mutate();
              }}
            />
          )}

          {offerConnect && (
            <form
              className="flex flex-wrap items-end gap-3 border-t border-slate-200 pt-4 dark:border-slate-800"
              onSubmit={(event) => {
                event.preventDefault();
                if (withToken.isPending) return;
                // No argument: the mutation reads the field itself, so the token
                // never becomes a variable anything keeps.
                withToken.mutate();
              }}
            >
              <div className="flex max-w-full flex-col gap-1">
                <label
                  htmlFor={tokenField}
                  className="text-xs text-slate-500 dark:text-slate-400"
                >
                  Personal access token
                </label>
                <input
                  id={tokenField}
                  type="password"
                  required
                  autoComplete="off"
                  readOnly={withToken.isPending}
                  value={token}
                  onChange={(event) => {
                    setToken(event.target.value);
                  }}
                  className={`w-72 max-w-full ${FIELD}`}
                />
              </div>
              <button
                type="submit"
                {...waiting(withToken.isPending)}
                className={SECONDARY_BUTTON}
              >
                Connect with token
              </button>
              <span className={MUTED}>
                For a browser that cannot finish the sign-in. Sent once and
                stored by the server; this screen never shows it again.
              </span>
            </form>
          )}
        </>
      )}
    </>
  );
}

/** Whether an identity is on file, whose it is and since when. */
function Standing({ identity }: { identity: GithubIdentity | null }) {
  if (identity?.connected !== true) {
    return <p className="text-sm">Not connected</p>;
  }
  const store = identity.tokenStore ?? "an unnamed store";
  const since =
    identity.connectedAt === null
      ? ""
      : `since ${formatDay(identity.connectedAt)} `;
  return (
    <div className="flex flex-col gap-1">
      <p className="text-sm">
        {identity.login === null
          ? "Connected as an account GitHub did not name"
          : `Connected as @${identity.login}`}
      </p>
      <p className={MUTED}>{`Connected ${since}(${store})`}</p>
    </div>
  );
}

/**
 * A device sign-in, mid-flight: the code, where to type it, and the fact that
 * the app is now waiting on a window somebody else has to visit.
 */
function DeviceFlow({ pending }: { pending: GithubPending }) {
  const minutes = Math.round(pending.expiresInSecs / 60);
  return (
    <div className="flex flex-col items-start gap-2">
      {/*
        The code is the one thing here somebody has to read off and retype, so
        it is set large and in the mono face every identifier in this app
        wears, with the letters spaced apart.
      */}
      <p className="font-mono text-display tracking-widest">
        {pending.userCode}
      </p>
      <a
        href={pending.verificationUrl}
        target="_blank"
        rel="noreferrer"
        className={`text-sm text-accent-700 underline underline-offset-2 hover:no-underline dark:text-accent-400 ${FOCUS_RING}`}
      >
        Open github.com and enter the code
      </a>
      <p className={MUTED}>
        Waiting for the browser confirmation.
        {minutes > 0 &&
          ` The code is good for about ${String(minutes)} minutes.`}
      </p>
    </div>
  );
}

/**
 * Forgetting your credential, behind a second press.
 *
 * Two steps rather than a browser confirm, for the reason the settings screen
 * gives: a dialog the browser owns cannot be reached by a test, cannot be
 * styled and cannot be dismissed by the keyboard the way the rest of this can.
 */
function Disconnect({
  pending,
  onDisconnect,
}: {
  pending: boolean;
  onDisconnect: () => void;
}) {
  const [confirming, setConfirming] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);

  /** Give up on the pending disconnect, and hand the focus back to what asked. */
  function abandon() {
    setConfirming(false);
    trigger.current?.focus();
  }

  return (
    <div
      className="flex flex-wrap items-center gap-2"
      onKeyDown={(event) => {
        if (event.key === "Escape" && confirming) {
          event.stopPropagation();
          abandon();
        }
      }}
      onBlur={(event) => {
        // Only when the focus actually landed somewhere else: a `focusout`
        // with no destination is what a click looks like mid-flight, and
        // taking the confirmation away there would eat the second press this
        // exists to require.
        const next = event.relatedTarget;
        if (confirming && focusLeft(event.currentTarget, next)) {
          setConfirming(false);
        }
      }}
    >
      <button
        ref={trigger}
        type="button"
        aria-expanded={confirming}
        {...waiting(pending)}
        onClick={() => {
          if (pending) return;
          setConfirming(true);
        }}
        className={DANGER_BUTTON}
      >
        Disconnect
      </button>
      {confirming && (
        <>
          <button
            type="button"
            autoFocus
            onClick={() => {
              setConfirming(false);
              onDisconnect();
            }}
            className={DANGER_BUTTON}
          >
            Confirm disconnect
          </button>
          <button type="button" onClick={abandon} className={SECONDARY_BUTTON}>
            Keep
          </button>
          <span className={MUTED}>
            Your shared proposals stay where they are; sharing again needs a
            connected identity.
          </span>
        </>
      )}
    </div>
  );
}

/** A token still shown, and whether a rotate made it. It lives only here. */
interface ShownToken extends IssuedMcpToken {
  rotated: boolean;
}

/** The id of a row's Rotate button, which takes the focus back after Done. */
function rotateButtonId(id: number): string {
  return `rotate-token-${String(id)}`;
}

/**
 * The card an agent's own MCP token lives behind: issue, rotate, revoke.
 *
 * Shown to every signed-in account, viewers included - an agent acts as the
 * account that issued its token, so a viewer's agent can read but never
 * write, which is a fact about the token rather than about this card.
 *
 * Every verb here is offered even on a read-only instance, unlike the
 * identity card above: `service.read_only` protects the knowledge, and a
 * token is account state rather than knowledge, in the accounts database
 * beside the password that logs the same person in. It is also the one place
 * an agent most needs to be issued a token - a read-only team server still
 * runs with `auth.mcp` on, and a reading agent cannot connect at all without
 * one. Nothing here asks the server whether that is allowed before offering
 * it, the same rule the account-admin screen follows: the server decides,
 * every time, and a refusal comes back in its own words, beside the form or
 * under the row that asked.
 *
 * The one secret this screen ever holds is a freshly issued or rotated
 * token, and it lives in {@link reveal} alone - a plain field of this
 * component, never a browser store, and never React Query's own data either.
 * `useMutation` caches whatever a `mutationFn` returns for as long as the
 * mutation itself is kept (`reset()` clears an observer's own view of it, but
 * the `Mutation` entry it points at stays in the `MutationCache` regardless,
 * which a query-core mutation resolves to a promise before this component
 * could act on it). So `issue` and `rotate` below never let the secret reach
 * that return value at all: their `mutationFn` calls the route, hands the raw
 * reply to `reveal` as a side effect, and returns nothing. A token stands in
 * the card until its Done, which takes it out of `reveal` and so out of the
 * DOM for good; nothing else on the page closes it, except that the token
 * itself ends (a revoke, or the next rotate). A second token does not replace
 * the first.
 */
// Exported, unlike every other card in this file, so a test can mount it
// under a `QueryClient` of its own and inspect that client's
// `MutationCache` directly - the only way to pin that the secret returned by
// `issue`/`rotate` above never becomes the value React Query retains (see
// their `mutationFn` comments). Nothing here needs router or auth context, so
// the export costs nothing beyond this one seam.
export function AgentAccessCard() {
  const queryClient = useQueryClient();
  const labelField = useId();
  const [label, setLabel] = useState("");
  // One answer at a time: beside the form, under the row of a token, or under
  // the heading when that row is gone.
  const [answer, setAnswer] = useState<{
    at: "head" | "issue" | McpTokenInfo;
    notice: Notice;
  } | null>(null);
  // The newest first.
  const [reveal, setReveal] = useState<ShownToken[]>([]);
  const heading = useRef<HTMLHeadingElement>(null);
  const labelInput = useRef<HTMLInputElement>(null);

  const tokens = useQuery({
    queryKey: MCP_TOKENS_KEY,
    queryFn: fetchMcpTokens,
  });

  const invalidate = () =>
    refreshAfterWrite(queryClient, { queryKey: MCP_TOKENS_KEY });

  const issue = useMutationOnce({
    // Never retried: the client default inherits `retry: 1` for anything but
    // a 4xx, which is right for a query and wrong here - a POST that reached
    // the server and committed, then failed on the way back (a dropped
    // connection, or a 2xx whose body could not be read), would otherwise be
    // sent again and mint a second token whose secret nobody sees. The house
    // idiom for exactly this (`ProposalsCard.tsx`, `FirstRunSetup.tsx`).
    retry: false,
    mutationFn: async (issuedLabel: string) => {
      const issued = await issueMcpToken(issuedLabel);
      setReveal((old) => [{ ...issued, rotated: false }, ...old]);
    },
    onMutate: () => {
      setAnswer(null);
    },
    onSuccess: (_done, sent) => {
      // What was typed for the next one meanwhile stays.
      setLabel((now) => (now === sent ? "" : now));
      void invalidate();
    },
    onError: (error: Error) => {
      setAnswer({ at: "issue", notice: problemOf(error) });
    },
  });

  const rows = tokens.data ?? [];
  const about = answer !== null && typeof answer.at === "object" && answer.at;
  const answeredRow = about && rows.find((token) => token.id === about.id);
  const headNotice =
    answer === null || answer.at === "issue" || answeredRow
      ? null
      : about
        ? { ...answer.notice, text: `${about.label}: ${answer.notice.text}` }
        : answer.notice;

  return (
    <section
      aria-labelledby="agent-access"
      className="flex flex-col gap-4 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <div>
        <h2
          id="agent-access"
          ref={heading}
          tabIndex={-1}
          className="scroll-mt-20 text-section focus:outline-none"
        >
          Agent access
        </h2>
        <p className={`mt-1 ${MUTED}`}>
          The tokens an agent authenticates the daemon with. An agent acts as
          the account that issued its token, so yours can do whatever your own
          account can and nothing more.
        </p>
      </div>

      <Answer notice={headNotice} />

      {/* Above the list: it grows by the new token's row a moment later, which
          would push the token's buttons out of the window. */}
      {reveal.map((one) => (
        <div key={one.token} className="flex flex-col gap-2">
          <Answer
            notice={{
              kind: "done",
              text: one.rotated
                ? `Rotated ${one.label}. The old token does not work any more.`
                : `Issued a token for ${one.label}.`,
            }}
          />
          <ShownOnce
            label={
              reveal.length > 1
                ? `Token for ${one.label} (token ${String(one.id)})`
                : `Token for ${one.label}`
            }
            copyLabel="Copy the token"
            value={one.token}
            note={
              <div className="flex flex-col gap-1 text-sm">
                <p>
                  Add this header to the crystalline entry in your agent&apos;s
                  MCP registration:
                </p>
                <code className="rounded bg-slate-100 px-2 py-1 wrap-anywhere dark:bg-slate-800">
                  Authorization: Bearer {one.token}
                </code>
              </div>
            }
            onDone={() => {
              setReveal((old) => old.filter((other) => other !== one));
              const asked = one.rotated
                ? document.getElementById(rotateButtonId(one.id))
                : null;
              (asked ?? labelInput.current)?.focus();
            }}
          />
        </div>
      ))}

      {tokens.error && (
        <ProblemNotice
          error={tokens.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {tokens.isPending ? (
        <p className={MUTED}>Reading your tokens</p>
      ) : rows.length === 0 ? (
        !tokens.error && <p className={MUTED}>No tokens issued yet.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-sm">
            <caption className="sr-only">Your MCP tokens</caption>
            <thead className="text-caption font-semibold text-slate-500 dark:text-slate-400">
              <tr>
                <th scope="col" className="px-2 py-2">
                  Label
                </th>
                <th scope="col" className="px-2 py-2 max-sm:hidden">
                  Created
                </th>
                <th scope="col" className="px-2 py-2">
                  Last used
                </th>
                <th scope="col" className="px-2 py-2">
                  Actions
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((token) => (
                <Fragment key={token.id}>
                  <TokenRow
                    token={token}
                    name={
                      rows.filter((row) => row.label === token.label).length > 1
                        ? `${token.label} (token ${String(token.id)})`
                        : token.label
                    }
                    onAsked={() => {
                      setAnswer(null);
                    }}
                    onRotated={(issued) => {
                      // The token it replaced is dead, shown or not.
                      setReveal((old) => [
                        { ...issued, rotated: true },
                        ...old.filter((one) => one.id !== token.id),
                      ]);
                    }}
                    onRevoked={() => {
                      setReveal((old) =>
                        old.filter((one) => one.id !== token.id),
                      );
                      setAnswer({
                        at: "head",
                        notice: {
                          kind: "done",
                          text: `The token ${token.label} is revoked.`,
                        },
                      });
                    }}
                    onRefused={(error) => {
                      // Gone on the server, so what is shown is dead.
                      if (error instanceof ApiProblem && error.status === 404) {
                        setReveal((old) =>
                          old.filter((one) => one.id !== token.id),
                        );
                      }
                      setAnswer({ at: token, notice: problemOf(error) });
                    }}
                    onSettled={() => void invalidate()}
                    toHeading={() => heading.current?.focus()}
                  />
                  {answeredRow === token && answer && (
                    <AnswerRow notice={answer.notice} columns={4} />
                  )}
                </Fragment>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <form
        className="flex flex-wrap items-end gap-3 border-t border-slate-200 pt-4 dark:border-slate-800"
        onSubmit={(event) => {
          event.preventDefault();
          if (issue.isPending) return;
          issue.mutate(label);
        }}
      >
        <div className="flex max-w-full flex-col gap-1">
          <label
            htmlFor={labelField}
            className="text-xs text-slate-500 dark:text-slate-400"
          >
            Label
          </label>
          <input
            id={labelField}
            ref={labelInput}
            required
            autoComplete="off"
            placeholder="laptop, or the agent it is for"
            value={label}
            onChange={(event) => {
              setLabel(event.target.value);
            }}
            className={`w-56 max-w-full ${FIELD}`}
          />
        </div>
        <Answer notice={answer?.at === "issue" ? answer.notice : null} />
        <button
          type="submit"
          aria-disabled={issue.isPending}
          className={CONNECT_BUTTON}
        >
          Issue token
        </button>
      </form>
    </section>
  );
}

/**
 * One token row: what it is called, when it was issued, when it last
 * resolved, and its two buttons. Both ask first, one question at a time,
 * under the row and across its whole width.
 */
function TokenRow({
  token,
  name,
  onAsked,
  onRotated,
  onRevoked,
  onRefused,
  onSettled,
  toHeading,
}: {
  token: McpTokenInfo;
  /** What its buttons call it: the label, with the number beside a twin. */
  name: string;
  /** A change is being sent, so the last answer goes. */
  onAsked: () => void;
  /** Handed the new secret, which goes nowhere else. */
  onRotated: (issued: IssuedMcpToken) => void;
  onRevoked: () => void;
  onRefused: (error: Error) => void;
  /** The list has to be read again: also after a refusal, which can mean that
   *  the token is gone, or that a change was made and its answer lost. */
  onSettled: () => void;
  /** Takes the focus of a row that is about to go. */
  toHeading: () => void;
}) {
  const question = useQuestion<"rotate" | "revoke">();
  const row = useRef<HTMLTableRowElement>(null);
  const rotateText = useId();

  const rotate = useMutation({
    // Same reasoning as `issue`: a retried rotate is a second live secret for
    // one request.
    retry: false,
    onMutate: onAsked,
    mutationFn: async () => {
      onRotated(await rotateMcpToken(token.id));
    },
    onError: onRefused,
    onSettled,
  });

  const revoke = useMutation({
    onMutate: onAsked,
    mutationFn: () => revokeMcpToken(token.id),
    onSuccess: () => {
      // Not from somebody who went on to another control meanwhile.
      const active = document.activeElement;
      if (
        row.current ? !focusLeft(row.current, active) : active === document.body
      ) {
        toHeading();
      }
      onRevoked();
    },
    onError: onRefused,
    onSettled,
  });

  const busy = rotate.isPending || revoke.isPending;

  return (
    <>
      <tr
        ref={row}
        className="border-t border-slate-200 align-top dark:border-slate-800"
      >
        <th scope="row" className="px-2 py-2 font-normal">
          <span className={NAME_CELL}>{token.label}</span>
        </th>
        <td className="px-2 py-2 tabular-nums max-sm:hidden">
          <span className={DATE_CELL}>{formatDay(token.created_at)}</span>
        </td>
        <td className="px-2 py-2 tabular-nums">
          <span className={DATE_CELL}>
            {token.last_used == null ? (
              <span className="text-slate-500 dark:text-slate-400">Never</span>
            ) : (
              formatDay(token.last_used)
            )}
          </span>
        </td>
        <td className="px-2 py-2">
          <div className="flex flex-wrap items-center gap-2 sm:flex-nowrap">
            <button
              id={rotateButtonId(token.id)}
              type="button"
              aria-label={`Rotate ${name}`}
              aria-expanded={question.asking === "rotate"}
              aria-disabled={busy}
              onClick={(event) => {
                if (busy) return;
                question.ask("rotate", event);
              }}
              className={SECONDARY_BUTTON}
            >
              Rotate
            </button>
            <button
              type="button"
              aria-label={`Revoke ${name}`}
              aria-expanded={question.asking === "revoke"}
              aria-disabled={busy}
              onClick={(event) => {
                if (busy) return;
                question.ask("revoke", event);
              }}
              className={DANGER_BUTTON}
            >
              Revoke
            </button>
          </div>
        </td>
      </tr>
      {question.asking === "rotate" && (
        <RowBelow columns={4}>
          <div className="px-2">
            <DestructiveAction
              hideTrigger
              label="Rotate"
              confirmLabel="Confirm rotate"
              confirmAriaLabel={`Confirm rotate ${name}`}
              confirmDescribedBy={rotateText}
              pending={busy}
              details={
                <p id={rotateText}>
                  The agent that uses this token loses its access until it has
                  the new one.
                </p>
              }
              confirming
              onConfirmingChange={question.close}
              onConfirm={() => {
                rotate.mutate();
              }}
            />
          </div>
        </RowBelow>
      )}
      {question.asking === "revoke" && (
        <RowBelow columns={4}>
          <div className="px-2">
            <DestructiveAction
              hideTrigger
              label="Revoke"
              confirmLabel="Confirm revoke"
              confirmAriaLabel={`Confirm revoke ${name}`}
              pending={busy}
              confirming
              onConfirmingChange={question.close}
              onConfirm={() => {
                revoke.mutate();
              }}
            />
          </div>
        </RowBelow>
      )}
    </>
  );
}

/**
 * The card an account's connected OAuth clients live behind: which client
 * connected, since when, when it last used the connection, when its refresh
 * token expires, and a way to revoke it.
 *
 * Absent entirely on an instance where `auth.oauth` resolves off -
 * `capabilities.oauth`, the probe's own rendering signal, the same role
 * `canShare` plays for the share surfaces - the same call `SsoIdentityCard`
 * makes for a feature this instance does not have: a card offering to manage
 * clients that can never exist is noise on the one screen that is about this
 * account. The query itself is gated the same way (`enabled:
 * capabilities.oauth`), so an instance that never serves OAuth pays no round
 * trip for a card it will never draw.
 *
 * Shown to every signed-in account, viewers included, and offered on a
 * read-only instance too - a grant is account state in the accounts database,
 * the same reason {@link AgentAccessCard} is and for the same server-side
 * rule (`revoke_my_oauth_grant` is `read_only_exempt`). Never a token: only
 * hashes are stored server side, so this listing carries `client_name`,
 * `redirect_host`, `created_at`, `last_used` and `refresh_expires_at`, and
 * nothing more, ever.
 *
 * The listing also carries the grants that ended in the last seven days,
 * each with `ended` saying when and why. They are drawn under the table as
 * "Recently ended" with one plain sentence each ({@link grantEndedText}), so
 * a person whose client was signed out can see why instead of finding the
 * row gone. The server stops listing them after seven days; there is nothing
 * to dismiss here.
 *
 * Nothing here mints a grant. The only way one comes to exist is the
 * authorization code flow at `/authorize`, which is a client's journey, not
 * an action on this screen - this card only ever lists what already happened
 * there and lets it be taken back.
 *
 * A 404 on revoke is not shown as a failure: the server's non-idempotent
 * `DELETE` answers 404 for a grant that is already gone, whichever tab or
 * reason took it, and the button's job is done either way - the list is
 * refreshed and the server's own sentence is shown as a neutral notice, the
 * same `kind: "done"` path a genuine revoke takes, never `role="alert"` red
 * text over a row that no longer means anything.
 */
// Exported the same way `AgentAccessCard` is: so a test can mount it on its
// own. Unlike that card, this one needs the auth context for its gate.
export function OauthGrantsCard() {
  const { capabilities } = useAuth();
  const queryClient = useQueryClient();
  // Under the heading, or under the row of the grant whose revoke was refused.
  const [notice, setNotice] = useState<Notice | null>(null);
  const [refusedId, setRefusedId] = useState<number | null>(null);

  const grants = useQuery({
    queryKey: OAUTH_GRANTS_KEY,
    queryFn: fetchOauthGrants,
    enabled: capabilities.oauth,
  });

  const invalidate = () =>
    refreshAfterWrite(queryClient, { queryKey: OAUTH_GRANTS_KEY });

  const revoke = useMutation({
    mutationFn: (id: number) => revokeOauthGrant(id),
    onMutate: () => {
      setNotice(null);
      setRefusedId(null);
    },
    onSuccess: (_void, id) => {
      setNotice({
        kind: "done",
        text: "The client is disconnected.",
        takesFocus: rowHadFocus(grantRowId(id)),
      });
      void invalidate();
    },
    onError: (error: Error, id) => {
      // A grant that is already gone - revoked from another tab, expired,
      // whatever - is not a failure of this press: the button's job (making
      // sure this client is disconnected) is done either way. Refresh and
      // say so in the neutral notice, the same as a genuine revoke, rather
      // than leaving a red error over a row that no longer means anything.
      if (error instanceof ApiProblem && error.status === 404) {
        setNotice({
          kind: "done",
          text: problemDetail(error),
          takesFocus: rowHadFocus(grantRowId(id)),
        });
        void invalidate();
        return;
      }
      setRefusedId(id);
      setNotice(problemOf(error));
    },
  });

  if (!capabilities.oauth) {
    return null;
  }

  const all = grants.data ?? [];
  const rows = all.filter((grant) => grant.ended == null);
  const ended = all.filter((grant) => grant.ended != null);
  const refusedRow = rows.find((grant) => grant.id === refusedId);

  return (
    <section
      aria-labelledby="oauth-grants"
      className="flex flex-col gap-4 rounded border border-slate-200 p-4 dark:border-slate-800"
    >
      <div>
        <h2 id="oauth-grants" className="text-section">
          Connected clients
        </h2>
        <p className={`mt-1 ${MUTED}`}>
          The clients you connected through OAuth. Each one can do whatever your
          own account can, until you revoke it here.
        </p>
      </div>

      <Answer notice={refusedRow ? null : notice} />

      {grants.error && (
        <ProblemNotice
          error={grants.error}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}

      {grants.isPending ? (
        <p className={MUTED}>Reading your connected clients</p>
      ) : rows.length === 0 ? (
        !grants.error && <p className={MUTED}>No client connected yet.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-sm">
            <caption className="sr-only">Your connected OAuth clients</caption>
            <thead className="text-caption font-semibold text-slate-500 dark:text-slate-400">
              <tr>
                <th scope="col" className="px-2 py-2">
                  Client
                </th>
                <th scope="col" className="px-2 py-2 max-lg:hidden">
                  Redirects to
                </th>
                <th scope="col" className="px-2 py-2 max-lg:hidden">
                  Granted
                </th>
                <th scope="col" className="px-2 py-2 max-lg:hidden">
                  Last use
                </th>
                <th scope="col" className="px-2 py-2">
                  Refresh expires
                </th>
                <th scope="col" className="px-2 py-2">
                  Actions
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((grant) => (
                <Fragment key={grant.id}>
                  <GrantRow
                    grant={grant}
                    revoking={revoke.isPending && revoke.variables === grant.id}
                    onRevoke={() => {
                      revoke.mutate(grant.id);
                    }}
                  />
                  {refusedRow === grant && notice && (
                    <AnswerRow notice={notice} columns={6} />
                  )}
                </Fragment>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {ended.length > 0 && (
        <div>
          <h3 className="text-sm font-semibold">Recently ended</h3>
          <ul className={`mt-1 flex flex-col gap-1 ${MUTED}`}>
            {ended.map((grant) => (
              <li key={grant.id}>
                {grant.client_name} ({formatDay(grant.ended?.at ?? "")}):{" "}
                {grant.ended ? grantEndedText(grant.ended.reason) : null}
              </li>
            ))}
          </ul>
        </div>
      )}
    </section>
  );
}

/** One connected client: what it is called, where it goes, and when it was last used. */
function GrantRow({
  grant,
  revoking,
  onRevoke,
}: {
  grant: OauthGrantInfo;
  revoking: boolean;
  onRevoke: () => void;
}) {
  const [confirming, setConfirming] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);

  /** Give up on the pending revoke, and hand the focus back to what asked. */
  function abandon() {
    setConfirming(false);
    trigger.current?.focus();
  }

  return (
    <tr
      id={grantRowId(grant.id)}
      className="border-t border-slate-200 align-top dark:border-slate-800"
    >
      <th scope="row" className="px-2 py-2 font-normal">
        <span className={NAME_CELL}>{grant.client_name}</span>
        {/* On a narrow window, instead of the columns. */}
        <span className="block text-xs wrap-anywhere text-ink-3 lg:hidden">
          {`To ${grant.redirect_host}.`} Granted{" "}
          <span className="whitespace-nowrap">
            {formatDay(grant.created_at)}.
          </span>{" "}
          {grant.last_used == null ? (
            "Never used."
          ) : (
            <>
              Last used{" "}
              <span className="whitespace-nowrap">
                {formatDay(grant.last_used)}.
              </span>
            </>
          )}
        </span>
      </th>
      <td className="px-2 py-2 max-lg:hidden">
        <span className={CELL}>{grant.redirect_host}</span>
      </td>
      <td className="px-2 py-2 tabular-nums max-lg:hidden">
        <span className={DATE_CELL}>{formatDay(grant.created_at)}</span>
      </td>
      <td className="px-2 py-2 tabular-nums max-lg:hidden">
        <span className={DATE_CELL}>
          {grant.last_used == null ? (
            <span className="text-slate-500 dark:text-slate-400">Never</span>
          ) : (
            formatDay(grant.last_used)
          )}
        </span>
      </td>
      <td className="px-2 py-2 tabular-nums">
        <span className={DATE_CELL}>{formatDay(grant.refresh_expires_at)}</span>
      </td>
      <td className="px-2 py-2">
        {/*
          Two steps rather than a browser confirm, the reason every other
          destructive control on this screen gives; `aria-disabled` rather
          than `disabled` on both presses below, the newer of this app's two
          idioms for that (`MembersCard.tsx`'s own `DestructiveAction`) - a
          mutation in flight is a passing state rather than a certainty this
          side already holds, but keeping the trigger reachable and its state
          announced costs nothing while it lasts.
        */}
        <div
          className="flex flex-wrap items-center gap-2"
          onKeyDown={(event) => {
            if (event.key === "Escape" && confirming) {
              event.stopPropagation();
              abandon();
            }
          }}
          onBlur={(event) => {
            const next = event.relatedTarget;
            if (confirming && focusLeft(event.currentTarget, next)) {
              setConfirming(false);
            }
          }}
        >
          <button
            ref={trigger}
            type="button"
            aria-label={`Revoke ${grant.client_name} (#${grant.id})`}
            aria-expanded={confirming}
            aria-disabled={revoking}
            onClick={() => {
              if (revoking) {
                return;
              }
              setConfirming(true);
            }}
            className={DANGER_BUTTON}
          >
            Revoke
          </button>
          {confirming && (
            <>
              <button
                type="button"
                autoFocus
                aria-label={`Confirm revoke ${grant.client_name} (#${grant.id})`}
                aria-disabled={revoking}
                onClick={() => {
                  if (revoking) {
                    return;
                  }
                  setConfirming(false);
                  onRevoke();
                }}
                className={DANGER_BUTTON}
              >
                Confirm revoke
              </button>
              <button
                type="button"
                onClick={abandon}
                className={SECONDARY_BUTTON}
              >
                Keep
              </button>
            </>
          )}
        </div>
      </td>
    </tr>
  );
}
