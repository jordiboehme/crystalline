/**
 * The login screen.
 *
 * The one screen outside the app frame, so the one screen that has to say what
 * this is, and it has to say two things rather than one: which product this is,
 * and which of its faces you are standing at. So the card reads top to bottom
 * as the gem, CRYSTALLINE, Fluid, and the line about what the pairing is for.
 * Crystalline is what was learned and kept; fluid is what a person and a model
 * bring to the moment; this is where the two think in the same place. The line
 * says that once, quietly, and no other screen repeats it.
 *
 * The mark is the lattice cell the top bar and the favicon draw, tiled into
 * the trio three times. It is the same drawing rather than a copy of it, so a
 * retune of the accent ramp reaches this screen with the rest. The full
 * block-letter wordmark from the README and the serve banner is 87 columns
 * wide, more than twice this card at any legible monospace size, so the word
 * is set as ordinary letter-spaced text instead: readable beats faithful, and
 * a wordmark that is real text is a wordmark a screen reader can read. Only
 * the mark is art, and art is what `aria-hidden` is for.
 *
 * On an instance with no accounts at all there is nothing to log in to, so the
 * card carries the first-run wizard instead of the credentials form. Same
 * route, same gem, same wordmark: the door does not move because the instance
 * is new, and once the first admin exists the wizard is gone for good.
 *
 * When the instance has a single sign-on provider configured, its button sits
 * under the credentials form rather than above it: local accounts are what
 * this instance is built on and single sign-on is layered over them, and the
 * form is what a first-run admin and every account created here uses. The
 * button is a plain link, not a fetch - what follows is a redirect to the
 * provider's own domain and a redirect back, and a background fetch would
 * follow that hop invisibly and land nowhere anybody can type a password into.
 * When `RequireAuth` sent somebody here with a destination other than the
 * home screen in mind - the OAuth consent screen, most of all - the button
 * carries it as `return_to`, so the callback lands back where the sign-in
 * started. A destination of `/` carries nothing: that is already where the
 * server's own default lands a plain sign-in. A page that belongs to the
 * account signed in before is no `return_to` either, because the provider may
 * bring back somebody else: it waits in this tab (`signInReturn.ts`) and the
 * sign-in comes back to this screen. A direct visit to this
 * screen (no interrupted journey at all, `from` unset) and one interrupted
 * right at the home screen produce the identical bare link.
 *
 * The one rule worth stating: when the server refuses, its own `detail` is
 * what is shown, word for word. That text is product copy written where the
 * decision was made ("the name or password is wrong" is deliberately one
 * message for every way a login can fail, so nothing is learned about which
 * accounts exist), and a house message pasted over it would say less and
 * sometimes say something untrue.
 */

import { useQuery } from "@tanstack/react-query";
import { useEffect, useId, useState } from "react";
import { Link, Navigate, useLocation } from "react-router";

import { API_BASE, ApiProblem, navigateTo } from "../api/client";
import {
  PROVIDERS_KEY,
  fetchProviders,
  ssoSignInUrl,
  ssoSignInUrlTo,
} from "../api/sso";
import { GemTrio } from "../components/GemGlyph";
import { BUTTON, FOCUS_RING, waiting } from "../components/primitives";
import { useAuth } from "./AuthContext";
import type { FromLocation } from "./RequireAuth";
import { CARD_FIELD, CARD_LABEL } from "./card";
import { LOGIN_MUTATION_KEY } from "./keys";
import { forgetReturn, rememberReturn, rememberedReturn } from "./signInReturn";
import { ProblemNotice } from "../components/ProblemNotice";
import { useMutationOnce } from "../query/useMutationOnce";
import { LazyBoundary } from "../components/LazyBoundary";
import { lazyChunk } from "../lazyChunk";

/**
 * The first-run form, in a chunk of its own: one person sees it once in the
 * life of an instance, and the login screen is paid for by everybody.
 */
const FirstRunSetup = lazyChunk(() =>
  import("./FirstRunSetup").then((m) => ({ default: m.FirstRunSetup })),
);

/**
 * The single-use GitHub link the server sent this browser here from, when it
 * did: `GET /github/link/go` sends a browser without a session to
 * `/login?github_link=<nonce>`, and this screen opens the link again once
 * somebody is signed in. Only a value of the nonce's own shape (64 lowercase
 * hex characters) is believed, and the address is built here, so the query
 * can never send the browser anywhere but that one route of this instance.
 */
function githubLinkTarget(search: string): string | null {
  const nonce = new URLSearchParams(search).get("github_link");
  return nonce !== null && /^[0-9a-f]{64}$/.test(nonce)
    ? `${API_BASE}/github/link/go?n=${nonce}`
    : null;
}

export default function LoginPage() {
  const { user, capabilities, login } = useAuth();
  const location = useLocation();
  const nameField = useId();
  const passwordField = useId();
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  // What the setup endpoint said when it refused for good, kept here rather
  // than in the wizard: the wizard is what disappears when the probe is
  // re-read, and its last words are the reason this form is on screen instead.
  const [setupClosed, setSetupClosed] = useState<string | null>(null);

  // Where to go once this works: back to whatever `RequireAuth` interrupted,
  // or the home screen for someone who came here directly. A page that another
  // account had open is not for this one.
  const [kept] = useState(rememberedReturn);
  const from = (location.state as FromLocation | null)?.from ?? kept;
  const owner = from?.account ?? null;
  const destination =
    from && (owner === null || user === null || owner === user.name)
      ? `${from.pathname}${from.search}${from.hash}`
      : "/";
  const linkTarget = githubLinkTarget(location.search);

  // Which ways in this instance offers. Read on this screen only, and never
  // retried into a wall: an instance with no provider answers the same shape
  // with `enabled: false`, and an answer that never arrives simply leaves the
  // card as the credentials form it has always been.
  const providers = useQuery({
    queryKey: PROVIDERS_KEY,
    queryFn: fetchProviders,
    retry: false,
  });
  // The label is optional on the wire (a disabled provider has none), so the
  // enabled case reads it with a fallback rather than a cast: a button that
  // said "Sign in with null" would be worse than a generic one.
  const sso = providers.data?.oidc.enabled
    ? { name: providers.data.oidc.name ?? "single sign-on" }
    : null;

  const attempt = useMutationOnce({
    // Named so the expired-session recovery in the query layer leaves it
    // alone: a refused login is not an expired session.
    mutationKey: LOGIN_MUTATION_KEY,
    mutationFn: () => login(name, password),
  });

  // Signed in and no longer pending covers both the person who lands here
  // already authenticated and the one whose attempt just succeeded - one
  // condition, not two, and that is deliberate rather than an economy.
  //
  // An earlier version navigated imperatively from `onSuccess` instead, the
  // instant `login()` resolved. That call is not itself wrong, but it fires
  // from a promise continuation, and `login()`'s own success already means
  // the capability probe's cache entry is invalidated and refetched - `await
  // queryClient.invalidateQueries` in `AuthProvider` only resolves once that
  // refetch is done. What it does NOT mean is that this component has
  // re-rendered with the refetched `user` yet: TanStack Query delivers that
  // update to React through its own notify queue, which schedules onto a
  // macrotask (`setTimeout(fn, 0)` in `notifyManager`), one tick behind the
  // plain promise chain `onSuccess` runs on. So the imperative navigate
  // reliably fired a beat before `user` was visible anywhere else, including
  // to `RequireAuth` on the route it was sending the browser to. Once in a
  // while - reliably under load, rarely without it - `RequireAuth` mounted
  // for that route, read the still-stale signed-out value, and rendered its
  // own redirect back to `/login`; a moment later the real `user` update
  // landed, this guard fired and sent the browser forward again, but the
  // stray redirect's effect had already been scheduled and fired anyway,
  // bouncing a screen that had already mounted correctly.
  //
  // Deriving the navigation from this render instead closes it: `user` here
  // is read from the same context `RequireAuth` reads, so by the time this
  // guard can see it as signed in, every other consumer of that context
  // already agrees - there is no earlier, staler read left to race.
  const signedIn = user !== null && !attempt.isPending;

  // The link is an API route, not a screen of this app, so it is a whole-page
  // navigation rather than a router one.
  useEffect(() => {
    if (signedIn && linkTarget !== null) {
      navigateTo(linkTarget);
    }
  }, [signedIn, linkTarget]);

  // The page kept over single sign-on is for this one sign-in.
  useEffect(() => {
    if (signedIn) {
      forgetReturn();
    }
  }, [signedIn]);

  if (signedIn && linkTarget !== null) {
    return (
      <main className="flex min-h-screen items-center justify-center bg-slate-50 p-6 text-slate-700 dark:bg-slate-950 dark:text-slate-300">
        <p>Continuing to GitHub</p>
      </main>
    );
  }
  if (signedIn) {
    return <Navigate to={destination} replace />;
  }

  // Nobody has an account here yet, so there is nothing to log in to: the card
  // asks for the first admin instead.
  const firstRun = capabilities.needsSetup && !user;

  const problem = attempt.error;
  const message =
    problem instanceof ApiProblem
      ? problem.detail
      : problem
        ? "the login could not be sent"
        : null;

  // Anchored near the top, not centred: the providers answer lands a moment
  // after the form shows and adds the single sign-on link under it. In a
  // centred card that growth moved the form up by half of it, and a press on
  // Log in in that moment landed beside the button.
  return (
    <main className="flex min-h-screen items-start justify-center bg-slate-50 p-6 pt-[15vh] dark:bg-slate-950">
      <div className="w-full max-w-sm">
        {/*
          The mark, decorative on purpose: the word it stands over is right
          beneath it as text, so a screen reader is spared three drawn cubes
          that say nothing it can pronounce.
        */}
        <div className="mx-auto mb-3 w-fit">
          <GemTrio />
        </div>
        {/*
          Text, not art: the product's name has to survive being listened to.
          The letter spacing is what makes it read as the wordmark from the
          terminal banner rather than as a heading, which is what the name
          below it is.
        */}
        <p className="text-caption text-center font-mono tracking-[0.35em] text-slate-600 select-none dark:text-slate-400">
          CRYSTALLINE
        </p>
        <h1 className="text-display mt-1 text-center text-slate-900 dark:text-slate-50">
          Fluid
        </h1>
        <p className="mt-1 text-center text-sm text-slate-600 dark:text-slate-400">
          mind-meld your fluid thoughts with your AI's crystalline intelligence
        </p>

        {/*
          Why this card changed under somebody who was mid-wizard: another
          browser, or a terminal, created the first admin first. The server's
          own sentence says it, and it stays until this tab is done with it.

          The region is mounted for the whole of the first-run flow rather than
          created with its text, because it is filled in the same commit that
          swaps the wizard for the login form and moves focus into it: a live
          region born with its content, next to a focus move, is announced
          unreliably. An instance that is already set up never enters this flow
          and gets the card exactly as it was.
        */}
        {(firstRun || setupClosed !== null) && (
          <p
            role="status"
            className={
              setupClosed === null
                ? undefined
                : "mt-6 rounded border border-slate-300 bg-slate-100 px-3 py-2 text-sm text-slate-700 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
            }
          >
            {setupClosed}
          </p>
        )}

        {firstRun ? (
          <LazyBoundary fallback={null}>
            <FirstRunSetup onGone={setSetupClosed} />
          </LazyBoundary>
        ) : (
          <form
            className="mt-8 flex flex-col gap-4"
            onSubmit={(event) => {
              event.preventDefault();
              if (attempt.isPending) return;
              attempt.mutate();
            }}
          >
            <div className="flex flex-col gap-1">
              <label htmlFor={nameField} className={CARD_LABEL}>
                Name
              </label>
              <input
                id={nameField}
                name="name"
                autoComplete="username"
                autoFocus
                required
                value={name}
                onChange={(event) => {
                  setName(event.target.value);
                }}
                className={CARD_FIELD}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor={passwordField} className={CARD_LABEL}>
                Password
              </label>
              <input
                id={passwordField}
                name="password"
                type="password"
                autoComplete="current-password"
                required
                value={password}
                onChange={(event) => {
                  setPassword(event.target.value);
                }}
                className={CARD_FIELD}
              />
            </div>

            {message && (
              <ProblemNotice
                error={problem ?? message}
                message={message}
                className="rounded border border-red-300 bg-red-50 px-3 py-2 text-sm text-red-800 dark:border-red-900 dark:bg-red-950 dark:text-red-200"
              />
            )}

            {/*
              The app's own primary tier, in the app's own accent: this screen
              is the first thing anybody sees of it, and it was the last one
              still wearing the blue the tiers replaced.
            */}
            <button
              type="submit"
              {...waiting(attempt.isPending)}
              className={`py-2 ${BUTTON.primary}`}
            >
              Log in
            </button>
          </form>
        )}

        {/*
          The other way in, when there is one. A link rather than a button
          because it navigates the whole page, and labelled with the
          provider's own name so somebody who was told "sign in with Contoso"
          reads the word they were told.
        */}
        {sso && !firstRun && (
          <div className="mt-6 flex flex-col gap-3">
            <div className="flex items-center gap-3">
              <span className="h-px flex-1 bg-slate-200 dark:bg-slate-800" />
              <span className="text-caption text-slate-500 dark:text-slate-400">
                or
              </span>
              <span className="h-px flex-1 bg-slate-200 dark:bg-slate-800" />
            </div>
            <a
              href={
                linkTarget !== null
                  ? ssoSignInUrlTo(linkTarget)
                  : ssoSignInUrl(
                      destination === "/"
                        ? undefined
                        : owner === null
                          ? destination
                          : "/login",
                    )
              }
              onClick={() => {
                if (from && owner !== null) {
                  rememberReturn(from);
                }
              }}
              className={`py-2 text-center ${BUTTON.secondary}`}
            >
              Sign in with {sso.name}
            </a>
          </div>
        )}

        {capabilities.anonymous && (
          <p className="mt-6 text-sm text-slate-600 dark:text-slate-400">
            This instance allows reading without an account.{" "}
            <Link
              to="/"
              className={`rounded underline underline-offset-2 hover:text-slate-900 dark:hover:text-slate-100 ${FOCUS_RING}`}
            >
              Browse anonymously
            </Link>
          </p>
        )}
      </div>
    </main>
  );
}
