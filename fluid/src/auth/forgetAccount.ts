/**
 * Everything this tab holds of the account that used it, dropped in one place:
 * after a log out that worked, and when the probe names another account, before
 * anything is drawn for that one. The saved drafts stay: they are kept under
 * the name of their account.
 */

import type { QueryClient } from "@tanstack/react-query";

import { dropLateAnswers } from "../api/client";
import { rememberJoin } from "../api/draftLinks";
import { INVITE_OFFER_KEY } from "../api/invites";
import { clearUploadNotices } from "../uploadNotices";
import { ME_QUERY_KEY } from "./keys";

export function forgetAccount(queryClient: QueryClient): void {
  dropLateAnswers();
  queryClient.removeQueries({
    // The probe says who is here now. An invite's offer belongs to the link
    // and not to an account, and its page reads it while a person signs in.
    predicate: (query) =>
      query.queryKey[0] !== ME_QUERY_KEY[0] &&
      query.queryKey[0] !== INVITE_OFFER_KEY[0],
  });
  // What a mutation sent and what came back stay here for minutes, an
  // invite's CSRF token among it.
  queryClient.getMutationCache().clear();
  clearUploadNotices();
  rememberJoin(null);
}
