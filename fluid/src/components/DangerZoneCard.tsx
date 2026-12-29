/**
 * The two ways of taking a domain away from the people who read it:
 * unregistering it, and changing who may see it at all.
 *
 * They sit together, in a box that wears the destructive button's own red
 * border, because what they have in common is what a reader needs warning
 * about: neither is undone by pressing something else afterwards.
 * Unregistering ends this instance's reach into a folder, or - on a virtual
 * domain, whose engrams are the database's - deletes them outright. Closing a
 * shared domain hides it from everybody who was reading it, and opening a
 * private one forgets the membership list on the way out.
 *
 * So both ask for the domain's name to be typed rather than for a second
 * press alone, which is what this app asks for a loss it can describe in one
 * sentence. The visibility control moved here from the members card for
 * exactly that reason: administering a team is one thing, and deciding who
 * may see everything in a domain is another.
 *
 * Taking the Reflection over from another server stands here too, for an
 * instance admin: it replaces every page the domain's Reflection holds here.
 * Moving only the evolve home stands below it: it replaces nothing, but it
 * decides for everybody where the scheduled evolve runs happen.
 *
 * On a domain GitHub governs, the visibility control is not drawn here:
 * the members card carries that domain's "who may read" switch, and
 * opening it forgets nobody.
 *
 * Who sees what follows the server's own gates rather than one flag for the
 * card. Both verbs need `Own`: an instance admin, or the owner of a private
 * domain. `DELETE /domains/{domain}` checks exactly that in the engine, and
 * so does the visibility route, so the card derives it once off the members
 * read - the same derivation the members card makes - and draws both
 * controls for it. A shared domain has no owner, so there both reduce to
 * "is an admin". A caller with neither right is drawn no card at all, rather
 * than an empty box headed "Danger zone".
 *
 * `confirming` is the screen's rather than the control's, because the command
 * palette offers the same unregister row: the keyboard route arms this exact
 * confirmation - and scrolls it into view, since it sits at the foot of a
 * long page - rather than skipping the step the control exists for.
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useEffect, useId, useRef, useState } from "react";
import { useNavigate } from "react-router";

import { unregisterDomain } from "../api/admin";
import { DOMAINS_QUERY_KEY } from "../api/domains";
import {
  fetchMembers,
  governanceOf,
  membersKey,
  sameAccount,
  setVisibility,
} from "../api/members";
import { useAuth } from "../auth/AuthContext";
import {
  DestructiveAction,
  READ_ONLY_REASON,
  RENAMING_REASON,
} from "./DestructiveAction";
import { EvolveHomeMove } from "./EvolveHomeMove";
import { refreshAfterWrite } from "../query/refreshAfterWrite";
import { ProblemNotice } from "./ProblemNotice";
import { ReflectionTakeover } from "./ReflectionTakeover";

export function DangerZoneCard({
  domain,
  kind,
  confirming,
  onConfirmingChange,
  renaming = false,
}: {
  domain: string;
  /** `file`, `virtual`, or null when the listing did not say. */
  kind: string | null;
  /** Whether the unregister confirmation is armed; the palette arms it too. */
  confirming: boolean;
  onConfirmingChange: (confirming: boolean) => void;
  /** Whether a rename has this domain paused, which disables both controls. */
  renaming?: boolean;
}): ReactElement | null {
  const { user, capabilities } = useAuth();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const headingId = useId();
  const [problem, setProblem] = useState<Error | string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const card = useRef<HTMLElement>(null);

  // The same read the members card makes, under the same key: react-query
  // serves both from one request, and this card needs only one fact off it -
  // which way round the visibility control points.
  const members = useQuery({
    queryKey: membersKey(domain),
    queryFn: () => fetchMembers(domain),
  });

  const unregister = useMutation({
    // A virtual domain's engrams are deleted with it and the server refuses to
    // guess that the loss was intended, so the confirmed press is what carries
    // `purge`: the typed name is the confirmation the flag stands for.
    mutationFn: () => unregisterDomain(domain, kind === "virtual"),
    onSuccess: () => {
      // The listing is what every sidebar, card and switcher draws from, and
      // the domain this screen is about is no longer in it.
      void refreshAfterWrite(queryClient, { queryKey: DOMAINS_QUERY_KEY });
      // Nowhere to stay: this address is now a wrong address.
      void navigate("/");
    },
    onError: (error: Error) => {
      onConfirmingChange(false);
      setProblem(error);
    },
  });

  const visibility = useMutation({
    mutationFn: (makePrivate: boolean) => setVisibility(domain, makePrivate),
    onSuccess: (_void, makePrivate) => {
      setProblem(null);
      setNotice(
        makePrivate
          ? "This domain is private now."
          : "This domain is shared with everyone.",
      );
      // The members card reads the same key and says which state the domain
      // is in beside its own heading, so it hears about this at once.
      void refreshAfterWrite(queryClient, { queryKey: membersKey(domain) });
    },
    onError: (error: Error) => {
      setProblem(error);
    },
  });

  // Armed from the palette, the card is very likely off screen: the reader
  // pressed a row in a dialog and the question is at the foot of the page.
  // `nearest` because a confirmation already in view must not jump. The
  // typed field is focused here too, rather than left to its own
  // `autoFocus`: the closing palette restores focus to its own trigger row
  // in a later passive effect's cleanup, and React runs every passive
  // unmount cleanup before any passive mount effect, so a plain `autoFocus`
  // (set during commit) loses the race and the palette's restore wins. This
  // effect is itself a passive mount effect, so it runs after that cleanup
  // and lands last.
  // False at first, so a card that mounts already armed - the front page's
  // palette row lands on the settings screen that way - scrolls to and
  // focuses its question too.
  const wasConfirming = useRef(false);
  // Every commit, and only once the card is drawn: a card that draws
  // nothing yet (its members read still out) has nothing to focus.
  useEffect(() => {
    if (card.current === null) {
      return;
    }
    if (confirming && !wasConfirming.current) {
      card.current.scrollIntoView?.({ block: "nearest" });
      card.current.querySelector<HTMLInputElement>("input")?.focus();
    }
    wasConfirming.current = confirming;
  });

  const owner = members.data?.owner ?? null;
  // `Own`, exactly as the members card derives it and as `set_visibility`
  // reads it: an instance admin holds it on every domain before the acl is
  // ever looked at, and a domain's owner holds it on that one domain. A
  // shared domain has no owner, so on that side this reduces to "is an
  // admin", which is what making a domain private asks for anyway.
  const own =
    capabilities.canAdminister ||
    (user !== null && owner !== null && sameAccount(owner, user.name));
  const isPrivate = members.data?.visibility === "private";
  // On a domain GitHub governs, who may read it is the members card's
  // switch, and nothing there is forgotten when it opens.
  const governed =
    members.data !== undefined && governanceOf(members.data).github;
  // `readOnly` is a certainty this side already holds, unlike a per-domain
  // right: the control is shown shut, with the reason as its accessible
  // description, rather than removed. See `READ_ONLY_REASON` itself.
  const disabledReason = capabilities.readOnly
    ? READ_ONLY_REASON
    : renaming
      ? RENAMING_REASON
      : undefined;
  const visibilityLabel = isPrivate ? "Share with everyone" : "Make private";

  // Nothing to offer, nothing to draw: a member or a manager administers the
  // team from the card above and reaches neither verb here.
  if (!capabilities.canAdminister && !own) {
    return null;
  }

  return (
    <section
      ref={card}
      aria-labelledby={headingId}
      className="flex flex-col gap-4"
    >
      <h2
        id={headingId}
        className="text-section text-red-700 dark:text-red-300"
      >
        Danger zone
      </h2>
      <p className="text-sm text-ink-3">
        These change the domain for everybody. Each one asks you to confirm.
      </p>

      {problem !== null && (
        <ProblemNotice
          error={problem}
          className="rounded bg-red-50 px-3 py-2 text-sm text-red-800 dark:bg-red-950 dark:text-red-200"
        />
      )}
      {notice !== null && (
        <p
          role="status"
          className="rounded bg-slate-50 px-3 py-2 text-sm text-slate-700 dark:bg-slate-900 dark:text-slate-300"
        >
          {notice}
        </p>
      )}

      {/*
        For an admin or a private domain's owner, the way `DELETE
        /domains/{domain}` decides it: the engine lets either through.
      */}
      {own && (
        <div className="flex flex-col gap-1">
          <DestructiveAction
            label="Unregister domain"
            confirmLabel="Confirm unregister"
            pending={unregister.isPending}
            disabledReason={disabledReason}
            requireMatch={domain}
            confirming={confirming}
            onConfirmingChange={onConfirmingChange}
            onConfirm={() => {
              setProblem(null);
              setNotice(null);
              unregister.mutate();
            }}
          />
          {/*
            What the second step says is not one sentence but two, and which one
            it is is a fact about the domain rather than a softening: a file
            domain keeps its markdown on disk and can be registered again from
            it, while a virtual domain's engrams are the database's and go with
            it. Saying "the files stay" over a virtual domain would be the app
            telling somebody their engrams are safe on the way to deleting them.

            A `kind` of null - a listing that has not landed - falls back to the
            file sentence, because virtual is the kind that has to be declared
            and every domain this app has ever registered from a folder answers
            `file`.
          */}
          {confirming && (
            <p className="text-caption text-slate-500 dark:text-slate-400">
              {kind === "virtual"
                ? "This domain's engrams live in the database and will be deleted with it; this cannot be undone, so download the archive first if you need a copy."
                : "The files stay on disk. This instance forgets the domain and drops it from search; registering the folder again brings it back."}
            </p>
          )}
        </div>
      )}

      {/*
        For a caller the server would let through, and drawn once the members
        read has landed, because which way this control points is that read's
        answer: offering "Make private" over a domain that already is one
        would be the card guessing in place of asking.
      */}
      {own && members.data !== undefined && !governed && (
        <div className="flex flex-col gap-1">
          <DestructiveAction
            label={visibilityLabel}
            confirmLabel={`Confirm ${visibilityLabel.toLowerCase()}`}
            pending={visibility.isPending}
            disabledReason={disabledReason}
            requireMatch={domain}
            onConfirm={() => {
              setProblem(null);
              setNotice(null);
              visibility.mutate(!isPrivate);
            }}
          />
          {/*
            The honest disk-truth sentence, beside the control it is about: a
            private domain is protected from the other accounts on this
            instance and from nobody else, and opening one throws away the
            list of who was invited into it.
          */}
          <p className="text-caption text-slate-500 dark:text-slate-400">
            {isPrivate
              ? "Opening this domain forgets who was invited into it."
              : "Private domains protect from other users of this instance, not from whoever operates the machine."}
          </p>
        </div>
      )}

      {/* Each asks for itself, and only for an instance admin. */}
      <ReflectionTakeover domain={domain} renaming={renaming} />
      <EvolveHomeMove domain={domain} renaming={renaming} />
    </section>
  );
}
