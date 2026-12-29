/**
 * The gate every screen except the login screen sits behind.
 *
 * There is exactly one condition: no account and no anonymous viewing. The
 * anonymous viewer is a real identity here, so it passes straight through; a
 * disabled account never reaches this point at all, because the provider
 * answered a 403 with its own screen.
 *
 * It is also where one account's screens end. Nothing a screen holds may go
 * over to another account, so the screens are mounted anew for each one, and
 * a person who takes over from another one starts at the home screen.
 */

import { Fragment, useState } from "react";
import { Navigate, Outlet, useLocation } from "react-router";

import { useAuth } from "./AuthContext";

/** Where the login screen looks for the place it should return you to. */
export interface FromLocation {
  from?: {
    pathname: string;
    search: string;
    hash: string;
    /**
     * The account that was signed in last in this tab, when there was one:
     * the page was its page, and nobody else is sent back to it.
     */
    account?: string;
  };
}

export function RequireAuth() {
  const { user, lastAccount, capabilities } = useAuth();
  const location = useLocation();
  const account = user?.name ?? null;
  // `left` is the page another person had open when this one took over.
  const [seen, setSeen] = useState<{
    account: string | null;
    left: string | null;
  }>({ account, left: null });
  if (seen.account !== account) {
    setSeen({
      account,
      left: seen.account !== null && account !== null ? location.key : null,
    });
  }

  if (!user && !capabilities.anonymous) {
    // The intended location rides along, so signing in lands where the browser
    // was going rather than dumping everyone on the home screen.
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

  if (seen.left === location.key) {
    return <Navigate to="/" replace />;
  }

  return (
    <Fragment key={account ?? ""}>
      <Outlet />
    </Fragment>
  );
}
