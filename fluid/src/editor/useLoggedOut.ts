/**
 * Whether the session behind an editor was logged out, for the writers of
 * its drafts: after a log out nothing more is written for the next person at
 * this browser. A draft from before it stays, it is the person's own.
 *
 * A question to ask at the moment of writing, not a state: the writers are
 * timers and cleanups, not renders. The function stays the same one.
 */

import { useCallback, useEffect, useRef } from "react";

import { LOGOUT_EVENT } from "../auth/keys";

export function useLoggedOut(): () => boolean {
  const loggedOut = useRef(false);
  useEffect(() => {
    const onLogout = () => {
      loggedOut.current = true;
    };
    window.addEventListener(LOGOUT_EVENT, onLogout);
    return () => {
      window.removeEventListener(LOGOUT_EVENT, onLogout);
    };
  }, []);
  return useCallback(() => loggedOut.current, []);
}
