/**
 * What a domain's front page and its settings screen both need to know about
 * the domain and the caller: the listing row, the members read, and the rules
 * the rename and write controls follow. One hook, so the two screens cannot
 * disagree about who may rename or why a control is shut.
 */

import { useQuery } from "@tanstack/react-query";

import { ApiProblem } from "./api/client";
import { DOMAINS_QUERY_KEY, fetchDomains } from "./api/domains";
import {
  fetchMembers,
  governanceOf,
  membersKey,
  sameAccount,
} from "./api/members";
import type { MembersResponse } from "./api/model";
import { useAuth } from "./auth/AuthContext";
import type { Capabilities } from "./auth/AuthContext";
import {
  READ_ONLY_REASON,
  RENAMING_REASON,
} from "./components/DestructiveAction";

/**
 * Whether this account holds the Manage right on a domain, read off the
 * members read the way the server reads it: uncapped, so an instance viewer
 * who manages the domain counts. That is the domain's owner, an instance
 * admin, a member at the manager level, and on a domain GitHub governs a
 * person GitHub lists as a manager. It is the rule behind the policy rows,
 * the whole MANIFEST edit, the rename and the members controls; unregistering
 * and visibility need Own (`own`), which a manager does not hold.
 */
export function mayManageDomain(
  data: MembersResponse | undefined,
  isAdmin: boolean,
  myName: string | null,
): boolean {
  if (isAdmin) {
    return true;
  }
  if (data === undefined || myName === null) {
    return false;
  }
  const owner = data.owner ?? null;
  if (owner !== null && sameAccount(owner, myName)) {
    return true;
  }
  if (
    data.members.some(
      (m) => m.level === "manager" && sameAccount(m.principal, myName),
    )
  ) {
    return true;
  }
  return (governanceOf(data).githubPeople ?? []).some(
    (person) =>
      person.level === "manager" &&
      person.account !== null &&
      person.account !== undefined &&
      sameAccount(person.account, myName),
  );
}

/**
 * Whether the MANIFEST editor is offered: the Manage right, and a domain a
 * write may land in. `canWrite` is the caller's own write verdict, which an
 * instance viewer never has (the listing caps it), yet the server takes a
 * viewer's MANIFEST save when the viewer manages the domain, so a viewer
 * only has to see neither the instance nor the domain shut. The write list is
 * the server's to apply: an account off it sees these doors and is refused
 * with the write list's own sentence.
 */
export function mayEditManifestIn(
  manage: boolean,
  canWrite: boolean,
  capabilities: Capabilities,
  domainLocked: boolean,
): boolean {
  // An editor in the same position (the listing marks a domain off its
  // write list as read-only too) is treated like a viewer, so the two roles
  // see the same doors; the server applies the write list itself.
  // An admin is not in that position: the listing's mark for an admin is a
  // real block, so it stays shut.
  const signedIn =
    (capabilities.role === "viewer" || capabilities.role === "editor") &&
    !capabilities.anonymous;
  return (
    manage &&
    (canWrite || (signedIn && !capabilities.readOnly && !domainLocked))
  );
}

export function useDomainRights(domain: string) {
  const { user, capabilities } = useAuth();
  const listing = useQuery({
    queryKey: DOMAINS_QUERY_KEY,
    queryFn: fetchDomains,
    // A rename in progress on THIS domain - this session's own, or another
    // live instance's sharing the same index - pauses it until it lands, and
    // the page has no other way to learn that it cleared: nothing here
    // pushes, so it polls. Keyed to this domain by name, not to "some domain
    // in the listing": a rename elsewhere is somebody else's page to poll.
    // Stopped rather than backed off once a fetch fails: a failing poll
    // every second would hammer a server that is already in trouble.
    refetchInterval: (query) => {
      if (query.state.status === "error") {
        return false;
      }
      const mine = query.state.data?.domains.find(
        (entry) => entry.name === domain,
      );
      return mine?.renaming === true ? 1000 : false;
    },
  });
  const summary = listing.data?.domains.find((entry) => entry.name === domain);
  // The members read the danger zone and the members card make, under the
  // same key, so one request serves all of them.
  const members = useQuery({
    queryKey: membersKey(domain),
    queryFn: () => fetchMembers(domain),
  });
  const owner = members.data?.owner ?? null;
  // An instance admin, or the owner of a private domain: the rule
  // unregistering and visibility enforce server side.
  const own =
    capabilities.canAdminister ||
    (user !== null && owner !== null && sameAccount(owner, user.name));
  // Owner, manager or instance admin: who may change the policies, edit the
  // MANIFEST and rename, all of which the server gates on Manage.
  const manage = mayManageDomain(
    members.data,
    capabilities.canAdminister,
    user?.name ?? null,
  );
  const isRenaming = summary?.renaming === true;
  const renameDisabledReason = capabilities.readOnly
    ? READ_ONLY_REASON
    : isRenaming
      ? RENAMING_REASON
      : undefined;
  /**
   * Every other write control - New engram, Edit MANIFEST, Import archive -
   * shares this one reason: a rename pauses the domain, and a write pressed
   * then would sit on that wait with no idea why.
   */
  const writeDisabledReason = isRenaming ? RENAMING_REASON : undefined;
  return {
    summary,
    listing,
    members,
    own,
    manage,
    isRenaming,
    renameDisabledReason,
    writeDisabledReason,
  };
}

/**
 * Whether this failure is the server saying there is nothing at that address.
 * A 404 it did not describe came from something in front of it, and says
 * nothing about the address.
 */
export function isMissing(error: unknown): boolean {
  return error instanceof ApiProblem && error.status === 404 && error.described;
}
