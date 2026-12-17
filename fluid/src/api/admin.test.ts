/**
 * The admin client layer: the GitHub connection, the domain lifecycle, a team
 * domain's sync state and the archive round trip.
 *
 * What is pinned here is what a screen cannot see for itself: which path each
 * verb calls, which method it calls it with, what it puts on the wire and what
 * it hands back. The token is the one with a rule of its own - it goes out in
 * the body of one request and exists nowhere else afterwards.
 */

import { describe, expect, it, vi } from "vitest";

import {
  MY_GITHUB_IDENTITY_KEY,
  SYNC_SUMMARY_KEY,
  archiveDownloadUrl,
  connectMyGithubIdentityToken,
  createDomain,
  disconnectGithub,
  disconnectMyGithubIdentity,
  discardChanges,
  draftConflictsKey,
  fetchChange,
  fetchConflict,
  fetchDraftConflict,
  fetchDraftConflicts,
  fetchGithubStatus,
  fetchMyGithubIdentity,
  fetchLocalChanges,
  fetchShareChanges,
  fetchSyncStatus,
  fetchSyncSummary,
  importArchive,
  previewArchive,
  readDiscardReceipt,
  readGithubStatus,
  readMyGithubIdentity,
  readMyGithubLink,
  readStackPlacement,
  refusalSentence,
  renameDomain,
  resolveConflict,
  resolveDraftConflict,
  shareDomain,
  sharePlanKey,
  startGithubConnect,
  startMyGithubIdentityDevice,
  submitGithubToken,
  syncDomain,
  syncStatusKey,
  unregisterDomain,
  withdrawProposal,
} from "./admin";
import { api } from "./client";

vi.mock("./client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./client")>();
  return { ...actual, api: vi.fn() };
});

const apiMock = vi.mocked(api);

/** A connected instance with a device flow still running on it. */
const PENDING_STATUS = {
  enabled: true,
  connected: false,
  user: null,
  token_store: null,
  pending: {
    user_code: "ABCD-1234",
    verification_url: "https://github.example/device",
    expires_in_secs: 900,
  },
  error: null,
};

/** A one-entry preview, as the server shapes it. */
const PREVIEW_REPORT = {
  domain: "eng",
  dry_run: true,
  entries: [
    {
      path: "alpha.md",
      status: "invalid",
      permalink: null,
      reason: "the frontmatter is not YAML",
      findings: [
        {
          rule: "E002",
          severity: "error",
          message: "status is required",
          line: 3,
        },
      ],
    },
  ],
  new: 0,
  collides: 0,
  written: 0,
  skipped: 0,
  invalid: 1,
  ignored: 0,
};

describe("the admin client layer", () => {
  it("reads a GitHub status out of its wire spelling", async () => {
    apiMock.mockResolvedValueOnce(PENDING_STATUS);
    const status = await fetchGithubStatus();

    expect(apiMock).toHaveBeenLastCalledWith("/settings/github");
    expect(status).toEqual({
      enabled: true,
      connected: false,
      user: null,
      tokenStore: null,
      pending: {
        userCode: "ABCD-1234",
        verificationUrl: "https://github.example/device",
        expiresInSecs: 900,
      },
      error: null,
      app: null,
      shareIdentity: null,
      shareIdentityDefault: false,
    });
  });

  it("reads the App block without a secret field in sight", () => {
    expect(
      readGithubStatus({
        enabled: true,
        connected: true,
        user: null,
        token_store: "GitHub App",
        pending: null,
        error: null,
        app: {
          app_id: 7,
          slug: "crystalline-kb",
          source: "keyring",
          client_id: "Iv23.kb",
          client_secret_set: false,
          install_url:
            "https://github.example/apps/crystalline-kb/installations/new",
          webhook_secret_set: true,
          error: null,
        },
      }).app,
    ).toEqual({
      appId: 7,
      slug: "crystalline-kb",
      source: "keyring",
      clientId: "Iv23.kb",
      clientSecretSet: false,
      webhookSecretSet: true,
      installUrl:
        "https://github.example/apps/crystalline-kb/installations/new",
      error: null,
      loading: false,
    });
  });

  it("reads a connected instance, and a flow that is not running", () => {
    expect(
      readGithubStatus({
        enabled: true,
        connected: true,
        user: "octo",
        token_store: "keyring",
        pending: null,
        error: "authorization denied",
      }),
    ).toEqual({
      enabled: true,
      connected: true,
      user: "octo",
      tokenStore: "keyring",
      pending: null,
      error: "authorization denied",
      app: null,
      shareIdentity: null,
      shareIdentityDefault: false,
    });
  });

  it("starts a device flow on its own route", async () => {
    apiMock.mockResolvedValueOnce(PENDING_STATUS);
    const status = await startGithubConnect();

    expect(apiMock).toHaveBeenLastCalledWith(
      "/settings/github/connect",
      expect.objectContaining({ method: "POST" }),
    );
    expect(status.pending?.userCode).toBe("ABCD-1234");
  });

  it("posts a token and keeps no copy of it", async () => {
    apiMock.mockResolvedValueOnce({
      enabled: true,
      connected: true,
      user: "octo",
      token_store: "keyring",
      pending: null,
      error: null,
    });
    const status = await submitGithubToken("ghp_secret");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/settings/github/token",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ token: "ghp_secret" }),
      }),
    );
    // The token leaves in that one body and nowhere else: nothing this module
    // hands back and nothing it holds carries it afterwards.
    expect(JSON.stringify(status)).not.toContain("ghp_secret");
    const module = await import("./admin");
    const held = Object.values(module).filter(
      (value) => typeof value !== "function",
    );
    expect(JSON.stringify(held)).not.toContain("ghp_secret");
  });

  it("forgets the credential with a DELETE", async () => {
    apiMock.mockResolvedValueOnce({ enabled: true, connected: false });
    const status = await disconnectGithub();

    expect(apiMock).toHaveBeenLastCalledWith(
      "/settings/github",
      expect.objectContaining({ method: "DELETE" }),
    );
    expect(status).toEqual({
      enabled: true,
      connected: false,
      user: null,
      tokenStore: null,
      pending: null,
      error: null,
      app: null,
      shareIdentity: null,
      shareIdentityDefault: false,
    });
  });

  it("reads my own GitHub identity out of its wire spelling", async () => {
    apiMock.mockResolvedValueOnce({
      account: "ada",
      connected: false,
      login: null,
      connected_at: null,
      token_store: null,
      pending: {
        user_code: "ABCD-1234",
        verification_url: "https://github.example/device",
        expires_in_secs: 900,
      },
      error: null,
    });
    const identity = await fetchMyGithubIdentity();

    // The caller's own, so no path segment names it: the session does.
    expect(apiMock).toHaveBeenLastCalledWith("/me/github-identity");
    expect(identity).toEqual({
      account: "ada",
      connected: false,
      login: null,
      connectedAt: null,
      tokenStore: null,
      pending: {
        userCode: "ABCD-1234",
        verificationUrl: "https://github.example/device",
        expiresInSecs: 900,
      },
      error: null,
      warning: null,
    });
  });

  it("reads a disconnect's warning in the server's words", () => {
    expect(
      readMyGithubIdentity({
        account: "ada",
        connected: false,
        warning: "unlinked here; revoke it in your GitHub settings",
      }).warning,
    ).toBe("unlinked here; revoke it in your GitHub settings");
  });

  it("reads my GitHub link, and takes a payload without the App flag as no App", () => {
    expect(
      readMyGithubLink({
        linked: true,
        login: "ada-gh",
        github_id: 501,
        host: "github.com",
        linked_at: "2026-10-28T09:12:44Z",
        token_live: true,
        pending: null,
        error: null,
        app_configured: true,
      }),
    ).toEqual({
      appConfigured: true,
      linked: true,
      login: "ada-gh",
      linkedAt: "2026-10-28T09:12:44Z",
      tokenLive: true,
      pending: null,
      error: null,
      shareIdentity: null,
    });
    // An older server says nothing about an App: the profile keeps its
    // older card rather than offering a link that cannot start.
    expect(readMyGithubLink({ linked: false }).appConfigured).toBe(false);
    expect(readMyGithubLink("nonsense").linked).toBe(false);
  });

  it("reads a connected identity, and a report that left fields out", () => {
    expect(
      readMyGithubIdentity({
        account: "ada",
        connected: true,
        login: "octo",
        connected_at: "2026-08-29T09:12:44Z",
        token_store: "keyring",
        pending: null,
        error: "the code expired before it was confirmed",
      }),
    ).toEqual({
      account: "ada",
      connected: true,
      login: "octo",
      connectedAt: "2026-08-29T09:12:44Z",
      tokenStore: "keyring",
      pending: null,
      error: "the code expired before it was confirmed",
      warning: null,
    });

    // This one is the card's poll as well as its read, so a field that is
    // briefly missing leaves the card saying "not connected" rather than
    // throwing inside a render. Nonsense reads the same way.
    const bare = {
      account: "",
      connected: false,
      login: null,
      connectedAt: null,
      tokenStore: null,
      pending: null,
      error: null,
      warning: null,
    };
    expect(readMyGithubIdentity({})).toEqual(bare);
    expect(readMyGithubIdentity("nonsense")).toEqual(bare);
    // A code with nowhere to type it is not something to put in front of
    // somebody, so half a pending block is no pending block.
    expect(
      readMyGithubIdentity({ pending: { user_code: "ABCD-1234" } }).pending,
    ).toBeNull();
  });

  it("starts my own device flow on its own route, and files it outside the domain family", async () => {
    apiMock.mockResolvedValueOnce({
      account: "ada",
      connected: false,
      pending: {
        user_code: "ABCD-1234",
        verification_url: "https://github.example/device",
        expires_in_secs: 900,
      },
    });
    const identity = await startMyGithubIdentityDevice();

    expect(apiMock).toHaveBeenLastCalledWith(
      "/me/github-identity/connect",
      expect.objectContaining({ method: "POST" }),
    );
    expect(identity.pending?.userCode).toBe("ABCD-1234");
    // A personal identity is nobody's domain content, so no bulk domain
    // invalidation reaches it.
    expect(MY_GITHUB_IDENTITY_KEY).toEqual(["me-github-identity"]);
    expect(MY_GITHUB_IDENTITY_KEY[0]).not.toBe(syncStatusKey("eng")[0]);
  });

  it("puts my token and keeps no copy of it", async () => {
    apiMock.mockResolvedValueOnce({
      account: "ada",
      connected: true,
      login: "octo",
      connected_at: "2026-08-29T09:12:44Z",
      token_store: "keyring",
    });
    const identity = await connectMyGithubIdentityToken("ghp_secret");

    // PUT rather than POST: this replaces the caller's one identity, so
    // re-pasting a token is the same request twice with the same result.
    expect(apiMock).toHaveBeenLastCalledWith(
      "/me/github-identity/token",
      expect.objectContaining({
        method: "PUT",
        body: JSON.stringify({ token: "ghp_secret" }),
      }),
    );
    expect(JSON.stringify(identity)).not.toContain("ghp_secret");
  });

  it("forgets my own credential with a DELETE", async () => {
    apiMock.mockResolvedValueOnce({ account: "ada", connected: false });
    const identity = await disconnectMyGithubIdentity();

    expect(apiMock).toHaveBeenLastCalledWith(
      "/me/github-identity",
      expect.objectContaining({ method: "DELETE" }),
    );
    expect(identity.connected).toBe(false);
    expect(identity.login).toBeNull();
  });

  it("registers a domain and reads where it landed", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "notes",
      root: "/srv/domains/notes",
      kind: "file",
    });
    const created = await createDomain({ mode: "local", name: "notes" });

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ mode: "local", name: "notes" }),
      }),
    );
    expect(created).toEqual({ domain: "notes", root: "/srv/domains/notes" });
  });

  it("unregisters a domain with a DELETE, and reads the receipt", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "team eng",
      files_kept: true,
      rooms_closed: 2,
    });
    const receipt = await unregisterDomain("team eng");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/team%20eng",
      expect.objectContaining({ method: "DELETE" }),
    );
    expect(receipt).toEqual({ filesKept: true, roomsClosed: 2 });
  });

  it("carries the purge confirmation when one was collected", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "mind",
      files_kept: false,
      rooms_closed: 0,
    });
    const receipt = await unregisterDomain("mind", true);

    // The server refuses a virtual domain's removal without this, because the
    // engrams are the database's and go with it. The flag is the confirmation
    // this app already collected, on the wire.
    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/mind?purge=true",
      expect.objectContaining({ method: "DELETE" }),
    );
    expect(receipt).toEqual({ filesKept: false, roomsClosed: 0 });
  });

  it("counts a sync report's lists as well as its numbers", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      branch: "main",
      last_checked: "2026-08-10T08:00:00Z",
      local_changes: 2,
      // The engine's status report carries the proposals themselves here; the
      // card wants how many there are, so a list counts as its own length.
      open_proposals: [{ number: 7 }, { number: 9 }],
      behind: false,
    });
    const status = await fetchSyncStatus("eng");

    expect(apiMock).toHaveBeenLastCalledWith("/domains/eng/sync");
    expect(status).toEqual({
      repo: "acme/kb",
      branch: "main",
      lastChecked: "2026-08-10T08:00:00Z",
      localChanges: 2,
      // The report said nothing about whose work it is, which is not the same
      // as saying none of it is this account's.
      ownedChanges: null,
      openProposals: 2,
      // Nothing declined and nothing conflicting is nothing to count: a report
      // that leaves the keys out says zero rather than "unknown".
      declinedProposals: 0,
      conflicts: 0,
      behind: false,
      probeError: null,
      // Neither key was sent, and neither is invented: a report with no mode
      // and no connection block says nothing about either rather than
      // guessing "github" and "connected".
      mode: null,
      connected: null,
      // The same two records the count above was taken from, as themselves.
      // Everything the fixture left out is filled in rather than left
      // undefined: a row draws a title and a status whatever arrived. The
      // default status is `open` for both lists, not the list's own name - a
      // record that arrives with no status at all is a report this side cannot
      // read, and guessing `declined` from the key it came under would put a
      // word on a chip that nothing said.
      proposals: [
        {
          number: 7,
          url: "",
          title: "",
          status: "open",
          reviewState: null,
          amendedUpstream: false,
          feedback: [],
          updatedAt: null,
          // Nobody is named for a record shared before the login was
          // recorded, rather than a login invented for it.
          authorLogin: null,
        },
        {
          number: 9,
          url: "",
          title: "",
          status: "open",
          reviewState: null,
          amendedUpstream: false,
          feedback: [],
          updatedAt: null,
          authorLogin: null,
        },
      ],
      conflictList: [],
      // A domain that takes changes directly sends neither draft key, and
      // neither is invented: nobody can draft there, so there is nothing to
      // report and nothing to hide. `drafts` is null rather than empty for the
      // same reason the count is - an empty list would say "nobody else is
      // drafting here", which is a fact this report did not state.
      reviewing: false,
      myDrafts: null,
      drafts: null,
      // The identity key the connection block carries on an instance that has
      // one: a report with no block says nothing about it rather than
      // defaulting to a mode nobody set.
      shareIdentity: null,
      // The four chain keys the route always sends, read out of a report that
      // sent none of them: nothing is stacked, nothing is wedged and neither
      // debt is outstanding. Quiet defaults rather than holes, because every
      // one of them is drawn as a badge or a banner when it is set.
      stackNumber: null,
      stackWedged: [],
      repairPending: false,
      stackLinkPending: false,
      // Nothing is kept on the forge, which is also what an older server that
      // never sent the key is read as.
      keptBranches: [],
      // A report that does not name the policy is a report from before there
      // were two of them, which is the one every domain shared under.
      sharing: "proposal",
      // An older server says nothing about the schedule: no button, and no
      // last result or next pull invented for it.
      maySync: false,
      lastResult: null,
      nextDue: null,
      rateLimitedUntil: null,
    });
    expect(syncStatusKey("eng")).toEqual(["domains", "eng", "sync"]);
  });

  it("reads who may sync and the pull schedule", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      may_sync: true,
      last_result: {
        outcome: "error",
        error: "connection refused",
        at: "2026-12-17T10:00:00Z",
      },
      next_due: "2026-12-17T10:05:00Z",
      rate_limited_until: "2026-12-17T11:00:00Z",
    });
    const status = await fetchSyncStatus("eng");
    expect(status.maySync).toBe(true);
    expect(status.lastResult).toEqual({
      outcome: "error",
      error: "connection refused",
      at: "2026-12-17T10:00:00Z",
    });
    expect(status.nextDue).toBe("2026-12-17T10:05:00Z");
    expect(status.rateLimitedUntil).toBe("2026-12-17T11:00:00Z");

    // A caller who may not sync is told only that the pull failed.
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      may_sync: false,
      last_result: { outcome: "error" },
    });
    const plain = await fetchSyncStatus("eng");
    expect(plain.maySync).toBe(false);
    expect(plain.lastResult).toEqual({
      outcome: "error",
      error: null,
      at: null,
    });

    // Success outcomes carry no reason, and anything malformed reads as
    // nothing: an unknown outcome, a string for the block, a "true" string.
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      may_sync: "true",
      last_result: { outcome: "applied", applied: 2, conflicts: 0 },
      next_due: 42,
    });
    const applied = await fetchSyncStatus("eng");
    expect(applied.maySync).toBe(false);
    expect(applied.lastResult).toEqual({
      outcome: "applied",
      error: null,
      at: null,
    });
    expect(applied.nextDue).toBeNull();
    for (const last_result of [{ outcome: "weird" }, "error", null]) {
      apiMock.mockResolvedValueOnce({
        domain: "eng",
        repo: "acme/kb",
        last_result,
      });
      expect((await fetchSyncStatus("eng")).lastResult).toBeNull();
    }
  });

  it("reads what a reviewing domain is holding, and for whom", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      my_drafts: 2,
      drafts: [
        { actor: "ada", entries: 2 },
        // A row with no name is dropped rather than drawn as a number beside
        // an empty cell, which would read as "somebody" and say nothing.
        { entries: 9 },
        { actor: "bo", entries: 1 },
      ],
    });
    const status = await fetchSyncStatus("eng");

    expect(status.reviewing).toBe(true);
    expect(status.myDrafts).toBe(2);
    expect(status.drafts).toEqual([
      { actor: "ada", entries: 2 },
      { actor: "bo", entries: 1 },
    ]);

    // A caller who may not see who else is drafting is sent no `drafts` key,
    // and a count the index could not answer arrives as null. Neither is an
    // empty list.
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      my_drafts: null,
    });
    const mine = await fetchSyncStatus("eng");
    expect(mine.reviewing).toBe(true);
    expect(mine.myDrafts).toBeNull();
    expect(mine.drafts).toBeNull();
  });

  it("reads where the domain's chain of stacked proposals stands", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      open_proposals: [{ number: 7 }, { number: 9 }],
      stack_number: 42,
      // A declined layer still carrying open layers above it, by number: that
      // number is what a reader withdraws or shares against.
      stack_wedged: [3, "nonsense"],
      repair_pending: true,
      stack_link_pending: true,
    });
    const status = await fetchSyncStatus("eng");

    expect(status.stackNumber).toBe(42);
    // Only the numbers: a wedged entry that is not one is nothing a screen can
    // address a proposal by.
    expect(status.stackWedged).toEqual([3]);
    expect(status.repairPending).toBe(true);
    expect(status.stackLinkPending).toBe(true);
  });

  it("reads the kept share branches, with and without a reason", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      kept_branches: [
        {
          branch: "crystalline/share-1",
          number: 3,
          onto: "main",
          why: "merged",
          kind: "base",
          blocked_by: 7,
          reason: "GitHub returned an unexpected answer (status 422): nope",
          message: "Branch crystalline/share-1 is kept.",
        },
        // No sentence to show, so nothing to draw: dropped.
        { branch: "crystalline/share-2", reason: "gone" },
        // No branch to key a row by: dropped.
        { message: "Branch ? is kept." },
        {
          branch: "crystalline/share-4",
          blocked_by: null,
          reason: null,
          message: "Branch crystalline/share-4 is kept.",
        },
      ],
    });
    const status = await fetchSyncStatus("eng");

    // The per-domain report, never the all-domains summary: the summary
    // passes on only the keys it lists, and kept branches are not among them.
    expect(apiMock).toHaveBeenCalledWith("/domains/eng/sync");
    expect(status.keptBranches).toEqual([
      {
        branch: "crystalline/share-1",
        message: "Branch crystalline/share-1 is kept.",
        reason: "GitHub returned an unexpected answer (status 422): nope",
        kind: "base",
      },
      {
        branch: "crystalline/share-4",
        message: "Branch crystalline/share-4 is kept.",
        reason: null,
        kind: null,
      },
    ]);
  });

  it("reads a chain whose linking call has not landed as pending, not as stack null", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      open_proposals: [{ number: 7 }, { number: 9 }],
      // Every layer exists; they are simply not grouped on the forge yet.
      stack_number: null,
      stack_wedged: [],
      repair_pending: false,
      stack_link_pending: true,
    });
    const status = await fetchSyncStatus("eng");

    expect(status.stackNumber).toBeNull();
    expect(status.stackLinkPending).toBe(true);
  });

  it("reads the mode and the connection the sync report carries", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      mode: "github",
      repo: "acme/kb",
      branch: "main",
      local_changes: 0,
      open_proposals: [],
      behind: false,
      connection: { connected: true, user: "octo", token_store: "keychain" },
    });
    const status = await fetchSyncStatus("eng");

    expect(status.mode).toBe("github");
    expect(status.connected).toBe(true);
  });

  it("reads how much of the waiting work is this session's own", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      local_changes: 5,
      owned_changes: 2,
      open_proposals: [],
    });
    const status = await fetchSyncStatus("eng");

    expect(status.localChanges).toBe(5);
    expect(status.ownedChanges).toBe(2);

    // Zero is an answer and stays one; a non-number is not an answer at all,
    // and folding it to zero would tell a reader none of the waiting work is
    // theirs on the word of a report that never said so.
    apiMock.mockResolvedValueOnce({
      repo: "acme/kb",
      local_changes: 5,
      owned_changes: 0,
      open_proposals: [],
    });
    expect((await fetchSyncStatus("eng")).ownedChanges).toBe(0);

    apiMock.mockResolvedValueOnce({
      repo: "acme/kb",
      local_changes: 5,
      owned_changes: "two",
      open_proposals: [],
    });
    expect((await fetchSyncStatus("eng")).ownedChanges).toBeNull();
  });

  it("reads the owned count on a summary row the same way", async () => {
    apiMock.mockResolvedValueOnce({
      domains: [
        { domain: "eng", local_changes: 5, owned_changes: 2 },
        { domain: "ops", local_changes: 3 },
      ],
    });
    const summary = await fetchSyncSummary();

    expect(summary.domains.map((entry) => entry.ownedChanges)).toEqual([
      2,
      null,
    ]);
  });

  it("reads which identity this instance shares as", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      open_proposals: [],
      connection: {
        connected: true,
        user: "octo",
        token_store: "keychain",
        share_identity: "personal",
        // The MACHINE owner's slot rides along in personal mode and is
        // deliberately not read: a share made here goes out as the SESSION's
        // identity. An unread key must not disturb the keys that are read.
        owner_identity: { account: "owner", connected: false, user: null },
      },
    });
    const status = await fetchSyncStatus("eng");

    expect(status.shareIdentity).toBe("personal");
    expect(status).not.toHaveProperty("ownerIdentity");
  });

  it("reads an instance-mode report as the mode it names", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      open_proposals: [],
      // The default mode, where there is no personal slot in play at all: the
      // block carries the mode and nothing else.
      connection: { connected: true, share_identity: "instance" },
    });
    const status = await fetchSyncStatus("eng");

    expect(status.shareIdentity).toBe("instance");
  });

  it("reads an identity key of nonsense as no answer rather than as a mode", async () => {
    apiMock.mockResolvedValueOnce({
      repo: "acme/kb",
      connection: { share_identity: 7, owner_identity: "nonsense" },
    });
    const status = await fetchSyncStatus("eng");

    // Only a word is a mode: a screen that read this as `personal` would swap
    // a working button for a connect link on an instance that never asked for
    // one.
    expect(status.shareIdentity).toBeNull();
  });

  it("reads the login a proposal was shared as, where the record names one", async () => {
    apiMock.mockResolvedValueOnce({
      repo: "acme/kb",
      open_proposals: [
        { number: 7, author_login: "octo" },
        // Shared before this was recorded, and a record that carries a
        // non-string where the login goes: both are "nobody named".
        { number: 9 },
        { number: 11, author_login: 42 },
      ],
    });
    const status = await fetchSyncStatus("eng");

    expect(status.proposals.map((proposal) => proposal.authorLogin)).toEqual([
      "octo",
      null,
      null,
    ]);
  });

  it("reads an instance with no credential on file as not connected", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      mode: "github",
      repo: "acme/kb",
      local_changes: 0,
      open_proposals: [],
      // The route reports a missing connection rather than refusing over it,
      // so `false` is an answer the card has to be able to say out loud.
      connection: { connected: false },
      probe_error: "no GitHub connection on this instance",
    });
    const status = await fetchSyncStatus("eng");

    expect(status.connected).toBe(false);
  });

  it("reads a connection block of nonsense as no answer rather than as false", async () => {
    // Absent, or present and unreadable, both mean "this report does not say".
    // Only a literal boolean is an answer, because the card acts on `false`.
    apiMock.mockResolvedValueOnce({
      repo: "acme/kb",
      connection: "nonsense",
    });
    expect((await fetchSyncStatus("eng")).connected).toBeNull();

    apiMock.mockResolvedValueOnce({
      repo: "acme/kb",
      connection: { connected: "yes" },
    });
    expect((await fetchSyncStatus("eng")).connected).toBeNull();
  });

  it("counts the declined proposals and the conflicts as well", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      branch: "main",
      last_checked: "2026-08-10T08:00:00Z",
      local_changes: 0,
      open_proposals: [],
      // The two exceptional lists, in the spelling `status_report_json` sends:
      // the records themselves, which the card wants as counts. A conflict is
      // the wire record and not the path string it is easy to mistake it for -
      // counting by length works either way, so the fixture carries the real
      // shape to keep the reader honest about what it is reading past.
      declined_proposals: [{ number: 3 }, { number: 4 }],
      conflicts: [
        {
          id: "9f3c1ab0",
          path: "notes/a.md",
          kind: "EditEdit",
          base_commit: "1111111111111111111111111111111111111111",
          upstream_commit: "2222222222222222222222222222222222222222",
          detected_at: "2026-08-10T07:59:00Z",
        },
      ],
      behind: false,
    });
    const status = await fetchSyncStatus("eng");

    expect(status.declinedProposals).toBe(2);
    expect(status.conflicts).toBe(1);
  });

  it("carries a failed probe's own words through", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      branch: "main",
      last_checked: "2026-08-09T08:00:00Z",
      local_changes: 2,
      open_proposals: [],
      // The report came back without the probe, so `behind` is unknown and
      // everything beside it is local state alone.
      behind: null,
      probe_error: "offline: could not reach api.github.com",
    });
    const status = await fetchSyncStatus("eng");

    expect(status.probeError).toBe("offline: could not reach api.github.com");
    expect(status.behind).toBeNull();
  });

  it("reads the proposals and the conflicts as themselves, both lists as one", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      open_proposals: [
        {
          number: 4,
          url: "https://github.example/acme/kb/pull/4",
          title: "Refine 2 engrams",
          // PascalCase on the wire, because the engine spells three of the
          // four states that way and only `withdrawn` lowercase.
          status: "Open",
          review_state: "changes_requested",
          amended_upstream: true,
          feedback: [
            {
              author: "ana",
              body: "needs a source",
              path: "notes/a.md",
              line: 12,
              submitted_at: "2026-08-21T10:00:00Z",
              kind: "review_comment",
            },
            // No body is nothing to show, so it never becomes a row.
            { author: "bo", submitted_at: "2026-08-21T11:00:00Z" },
          ],
          updated_at: "2026-08-21T10:05:00Z",
        },
        // No number is no handle to withdraw or link by: dropped rather than
        // drawn as a row nothing can be done to.
        { title: "A proposal with no number" },
      ],
      declined_proposals: [{ number: 2, status: "Declined" }],
      conflicts: [
        {
          id: "9f3c1ab0",
          path: "notes/a.md",
          kind: "EditEdit",
          detected_at: "2026-08-10T07:59:00Z",
        },
        // A bare path still counts above, but there is no id to open it by.
        "notes/b.md",
      ],
    });
    const status = await fetchSyncStatus("eng");

    // One list, open first: a row says which it is by the status it wears.
    expect(status.proposals.map((proposal) => proposal.number)).toEqual([4, 2]);
    expect(status.proposals.map((proposal) => proposal.status)).toEqual([
      "open",
      "declined",
    ]);
    expect(status.proposals[0]?.amendedUpstream).toBe(true);
    expect(status.proposals[0]?.reviewState).toBe("changes_requested");
    expect(status.proposals[0]?.feedback).toEqual([
      {
        author: "ana",
        body: "needs a source",
        path: "notes/a.md",
        line: 12,
        submittedAt: "2026-08-21T10:00:00Z",
        kind: "review_comment",
      },
    ]);
    expect(status.conflictList).toEqual([
      {
        id: "9f3c1ab0",
        path: "notes/a.md",
        kind: "EditEdit",
        detectedAt: "2026-08-10T07:59:00Z",
      },
    ]);
    // The counts still count everything, including what the lists dropped.
    expect(status.conflicts).toBe(2);
  });

  it("leaves draft conflicts out of the SyncCard count", async () => {
    // A reviewing domain's status lists the caller's own draft conflicts
    // after the folder's. They are settled from the domain page through the
    // draft routes, so the sync card neither counts them nor opens them
    // through the folder's route, and one conflict is never drawn twice.
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      repo: "acme/kb",
      conflicts: [
        {
          id: "9f3c1ab0",
          path: "notes/a.md",
          kind: "EditEdit",
          detected_at: "2026-08-10T07:59:00Z",
        },
        {
          id: "d1234567",
          path: "notes/b.md",
          kind: "EditEdit",
          moved_from: null,
          file: false,
          other: null,
          draft: true,
        },
      ],
    });
    const status = await fetchSyncStatus("eng");

    expect(status.conflicts).toBe(1);
    expect(status.conflictList.map((conflict) => conflict.id)).toEqual([
      "9f3c1ab0",
    ]);
  });

  it("reads a session's own draft conflicts and merged drafts off their own route", async () => {
    apiMock.mockResolvedValueOnce({
      conflicts: [
        {
          id: "d1234567",
          path: "notes/new.md",
          kind: "EditEdit",
          moved_from: "notes/old.md",
          other: null,
          file: false,
          draft: true,
        },
        {
          id: "d7654321",
          path: "assets/deck.pdf",
          kind: "UnknownStart",
          moved_from: null,
          other: null,
          file: true,
          draft: true,
        },
        // No id is nothing the dialog could open: dropped.
        { path: "notes/c.md", kind: "EditEdit" },
      ],
      merged: ["notes/x.md"],
    });
    const drafts = await fetchDraftConflicts("my eng");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/my%20eng/drafts/conflicts",
    );
    expect(drafts).toEqual({
      conflicts: [
        {
          id: "d1234567",
          path: "notes/new.md",
          kind: "EditEdit",
          movedFrom: "notes/old.md",
          other: null,
          pageKind: null,
          file: false,
        },
        {
          id: "d7654321",
          path: "assets/deck.pdf",
          kind: "UnknownStart",
          movedFrom: null,
          other: null,
          pageKind: null,
          file: true,
        },
      ],
      merged: ["notes/x.md"],
      settleNote: null,
    });
    // Filed with the domain's own reads: a plain GET that pulls nothing.
    expect(draftConflictsKey("eng")).toEqual([
      "domains",
      "eng",
      "draft-conflicts",
    ]);
  });

  it("reads one draft conflict's sides off the draft route", async () => {
    apiMock.mockResolvedValueOnce({
      id: "d1234567",
      path: "notes/a.md",
      kind: "AddressTaken",
      moved_from: null,
      other: "notes/z.md",
      base: "start",
      local: "mine",
      upstream: "theirs",
      upstream_sha256: "abc123",
      note: null,
      detected_at: null,
      draft: true,
    });
    const detail = await fetchDraftConflict("eng", "d1234567");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/drafts/conflicts/d1234567",
    );
    expect(detail).toEqual({
      id: "d1234567",
      path: "notes/a.md",
      kind: "AddressTaken",
      movedFrom: null,
      other: "notes/z.md",
      pageKind: null,
      file: false,
      base: "start",
      local: "mine",
      upstream: "theirs",
      upstreamSha256: "abc123",
      pageUpstream: null,
      oldDraft: null,
      movedTo: null,
      note: null,
    });
  });

  it("settles a draft conflict on the draft route and reads the receipt", async () => {
    apiMock.mockResolvedValueOnce({
      draft: true,
      kept: "theirs",
      kept_copy: true,
      kept_note: "A copy of your file is kept. Find it in your kept list.",
      remaining: 2,
      file: true,
    });
    const receipt = await resolveDraftConflict("eng", "d1234567", "theirs");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/drafts/conflicts/d1234567/resolve",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ resolution: "theirs" }),
      }),
    );
    expect(receipt).toEqual({
      kept: "theirs",
      keptCopy: true,
      keptNote: "A copy of your file is kept. Find it in your kept list.",
      draftWarning: null,
      remaining: 2,
    });

    apiMock.mockResolvedValueOnce({ kept: "merged", remaining: null });
    await resolveDraftConflict(
      "eng",
      "d1234567",
      "merged",
      "both lines",
      "abc123",
    );
    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/drafts/conflicts/d1234567/resolve",
      expect.objectContaining({
        body: JSON.stringify({
          resolution: "merged",
          content: "both lines",
          expected_upstream_sha256: "abc123",
        }),
      }),
    );
  });

  it("reads the draft conflicts a share plan names, in either key", async () => {
    const entry = {
      id: "d1234567",
      path: "notes/a.md",
      kind: "EditDelete",
      moved_from: null,
      other: null,
      file: false,
      draft: true,
    };
    apiMock.mockResolvedValueOnce({
      action: "create",
      changes: [],
      draft_conflicts: [entry],
    });
    expect((await fetchShareChanges("eng")).draftConflicts).toEqual([
      {
        id: "d1234567",
        path: "notes/a.md",
        kind: "EditDelete",
        movedFrom: null,
        other: null,
        pageKind: null,
        file: false,
      },
    ]);

    apiMock.mockResolvedValueOnce({
      action: "conflicts_pending",
      count: 1,
      changes: [],
      // A folder's conflict is never read as a draft's: it would take a box
      // away and open the draft dialog on an id the draft routes do not know.
      conflicts: [entry, { id: "c1", path: "notes/b.md", kind: "EditEdit" }],
    });
    expect(
      (await fetchShareChanges("eng")).draftConflicts.map((c) => c.id),
    ).toEqual(["d1234567"]);
  });

  it("reads the instance-wide summary, and files it outside the domain family", async () => {
    apiMock.mockResolvedValueOnce({
      connection: { connected: true, user: "octo", token_store: "keychain" },
      domains: [
        {
          domain: "eng",
          mode: "github",
          repo: "acme/kb",
          branch: "main",
          last_checked: "2026-08-10T08:00:00Z",
          local_changes: 2,
          open_proposals: 1,
          declined_proposals: 0,
          conflicts: 0,
        },
        // No name is no domain to share into, so it never becomes a row: the
        // name is the handle every screen reading this addresses a share by.
        { local_changes: 5 },
      ],
      errors: [],
    });
    const summary = await fetchSyncSummary();

    expect(apiMock).toHaveBeenLastCalledWith("/sync");
    // Only what a share action needs. The entry carries a repository, a branch
    // and a last-checked instant too, and none of them is read here: the card
    // that draws those reads the per-domain report.
    expect(summary).toEqual({
      connected: true,
      domains: [
        {
          domain: "eng",
          localChanges: 2,
          ownedChanges: null,
          openProposals: 1,
          declinedProposals: 0,
          conflicts: 0,
          // Chain health rides along with the row, because a picker has to
          // know which domains it can actually offer; where a domain sits IN
          // its chain stays on the per-domain report.
          stackWedged: [],
          repairPending: false,
          stackLinkPending: false,
        },
      ],
    });
    // And the key it is cached under, deliberately outside the `["domains"]`
    // family: reading this route probes GitHub, so a bulk domain invalidation
    // must never reach it.
    expect(SYNC_SUMMARY_KEY).toEqual(["sync-summary"]);
    expect(SYNC_SUMMARY_KEY[0]).not.toBe(syncStatusKey("eng")[0]);
  });

  it("reads a summary that counted nothing as zero, and no block as no answer", async () => {
    apiMock.mockResolvedValueOnce({ domains: [{ domain: "eng" }] });
    const summary = await fetchSyncSummary();

    // A count the report left out is none rather than a hole, and a report
    // with no connection block says nothing about the credential rather than
    // telling somebody to connect what is already connected.
    expect(summary.connected).toBeNull();
    expect(summary.domains).toEqual([
      {
        domain: "eng",
        localChanges: 0,
        ownedChanges: null,
        openProposals: 0,
        declinedProposals: 0,
        conflicts: 0,
        stackWedged: [],
        repairPending: false,
        stackLinkPending: false,
      },
    ]);
  });

  it("reads a summary row's chain health, so a picker can badge it", async () => {
    apiMock.mockResolvedValueOnce({
      domains: [
        {
          domain: "eng",
          local_changes: 2,
          stack_wedged: [3],
          repair_pending: true,
          stack_link_pending: false,
        },
      ],
    });
    const summary = await fetchSyncSummary();

    expect(summary.domains[0]?.stackWedged).toEqual([3]);
    expect(summary.domains[0]?.repairPending).toBe(true);
    expect(summary.domains[0]?.stackLinkPending).toBe(false);
  });

  it("reads an instance with no credential on file as not connected", async () => {
    // The summary reports a missing connection rather than refusing over it,
    // so `false` is an answer a share action has to be able to act on.
    apiMock.mockResolvedValueOnce({
      connection: { connected: false },
      domains: [],
    });

    expect((await fetchSyncSummary()).connected).toBe(false);
  });

  it("reads what a share would do, defaults included", async () => {
    apiMock.mockResolvedValueOnce({
      action: "update",
      effective_title: "Refine 2 engrams in kb",
      changes: [
        { path: "notes/a.md", kind: "modified", last_author: "human:ada" },
        // A change nobody is named for: an engram edited outside the engine,
        // or an older server that names nobody at all.
        { path: "notes/b.md", kind: "modified" },
        // A change with no path is not a file anybody can be shown.
        { kind: "modified" },
      ],
      number: 4,
      url: "https://github.example/acme/kb/pull/4",
    });
    const plan = await fetchShareChanges("eng");

    expect(apiMock).toHaveBeenLastCalledWith("/domains/eng/sync/changes");
    expect(plan).toEqual({
      action: "update",
      effectiveTitle: "Refine 2 engrams in kb",
      changes: [
        {
          path: "notes/a.md",
          kind: "modified",
          lastAuthor: "human:ada",
          sha: null,
        },
        { path: "notes/b.md", kind: "modified", lastAuthor: null, sha: null },
      ],
      number: 4,
      url: "https://github.example/acme/kb/pull/4",
      // An update carries no conflict count, and none is invented for it.
      count: null,
      // Nor any of the three fields the two stacked plans carry.
      topNumber: null,
      topTitle: null,
      layersAbove: null,
      // The policy a report that predates it is read under, which is the
      // behaviour that has always held, and the two fields only a direct
      // domain's plan fills in.
      sharing: "proposal",
      branch: null,
      title: null,
      // A plan that names no owner reads as the caller's own, as from an older server.
      own: true,
      // No sentence from the server about whose proposal is in the way.
      guidance: null,
      // No note: the plain share needs no sentence about how it will go.
      note: null,
      spellingNote: null,
      // No marker: the share adds nothing of its own.
      teamMarker: null,
      // No draft of this session's is in the way: an older server, too.
      draftConflicts: [],
    });
    // And the key it is cached under, which is deliberately not one of the
    // `["domains", ...]` keys every other read of a domain is filed under:
    // reading this route pulls the origin, so a bulk domain invalidation must
    // never reach it.
    expect(sharePlanKey("eng")).toEqual(["share-plan", "eng"]);
    expect(sharePlanKey("eng")[0]).not.toBe(syncStatusKey("eng")[0]);
  });

  it("reads the conflict count off a plan that is waiting on them", async () => {
    apiMock.mockResolvedValueOnce({
      action: "conflicts_pending",
      count: 2,
      effective_title: "",
      changes: [],
    });
    const plan = await fetchShareChanges("eng");

    // The one number that says how much work settling them is, before the
    // screen that settles them is opened.
    expect(plan.count).toBe(2);
    expect(plan.action).toBe("conflicts_pending");
  });

  it("reads the layer a stack would sit on, and the layers an amend rebuilds", async () => {
    apiMock.mockResolvedValueOnce({
      action: "stack",
      effective_title: "Refine 1 engram in kb",
      changes: [],
      top_number: 4,
      top_title: "Refine 2 engrams in kb",
    });
    const stack = await fetchShareChanges("eng");

    expect(stack.action).toBe("stack");
    expect(stack.topNumber).toBe(4);
    expect(stack.topTitle).toBe("Refine 2 engrams in kb");

    apiMock.mockResolvedValueOnce({
      action: "amend",
      effective_title: "Refine 1 engram in kb",
      changes: [],
      number: 4,
      url: "https://github.example/acme/kb/pull/4",
      layers_above: 2,
    });
    const amend = await fetchShareChanges("eng");

    // How much work the amend would rebuild, which is the whole difference
    // between amending the top layer and amending one under it.
    expect(amend.number).toBe(4);
    expect(amend.layersAbove).toBe(2);
  });

  it("reads a direct domain's plan: the policy, the branch and a blocking proposal's title", async () => {
    apiMock.mockResolvedValueOnce({
      action: "commit",
      branch: "main",
      sharing: "direct",
      effective_title: "t",
      changes: [],
    });
    const commit = await fetchShareChanges("eng");

    expect(commit.sharing).toBe("direct");
    expect(commit.branch).toBe("main");

    apiMock.mockResolvedValueOnce({
      action: "proposal_open",
      number: 4,
      url: "https://github.com/acme/knowledge/pull/4",
      title: "Refine",
      sharing: "direct",
      effective_title: "",
      changes: [],
    });
    const blocked = await fetchShareChanges("eng");

    // The proposal in the way, named: a direct domain cannot share past one.
    expect(blocked.title).toBe("Refine");
    expect(blocked.number).toBe(4);

    apiMock.mockResolvedValueOnce({
      action: "create",
      effective_title: "t",
      changes: [],
    });
    const older = await fetchShareChanges("eng");

    // A server that predates the policy shares the way it always did.
    expect(older.sharing).toBe("proposal");
    expect(older.branch).toBeNull();
  });

  it("reads the sync status's sharing policy and defaults an older report to proposal", async () => {
    apiMock.mockResolvedValueOnce({
      repo: "acme/knowledge",
      branch: "main",
      sharing: "direct",
      open_proposals: [],
      declined_proposals: [],
      conflicts: [],
    });
    expect((await fetchSyncStatus("eng")).sharing).toBe("direct");

    apiMock.mockResolvedValueOnce({
      repo: "acme/knowledge",
      branch: "main",
      open_proposals: [],
      declined_proposals: [],
      conflicts: [],
    });
    expect((await fetchSyncStatus("eng")).sharing).toBe("proposal");
  });

  it("shares a domain with the title and description it was given", async () => {
    apiMock.mockResolvedValueOnce({ outcome: "proposed", number: 4 });
    await shareDomain("team eng", { title: "From the UI" });

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/team%20eng/sync/share",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ title: "From the UI" }),
      }),
    );
  });

  it("names the open layer to amend on the share body", async () => {
    apiMock.mockResolvedValueOnce({
      outcome: "updated",
      proposal: { number: 4 },
    });
    await shareDomain("eng", { proposal: 4 });

    // The one field that turns a share from "stack a new layer" into "amend
    // this one", and it travels only when somebody chose a layer.
    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/sync/share",
      expect.objectContaining({ body: JSON.stringify({ proposal: 4 }) }),
    );
  });

  it("reads where a shared proposal sits in its chain, position first", () => {
    // The position is the gate and the number is named only when there is one:
    // a chain whose linking call failed carries real positions with a null
    // number, and "stack #null" would be worse than saying nothing.
    expect(
      readStackPlacement({ stack_number: 42, stack_position: [2, 3] }),
    ).toEqual({ stackNumber: 42, stackPosition: [2, 3] });
    expect(
      readStackPlacement({ stack_number: null, stack_position: [2, 3] }),
    ).toEqual({ stackNumber: null, stackPosition: [2, 3] });
    // Off the stacked path both are null rather than absent, and a position
    // that is not a pair of numbers is no position at all.
    expect(
      readStackPlacement({ stack_number: null, stack_position: null }),
    ).toEqual({ stackNumber: null, stackPosition: null });
    expect(
      readStackPlacement({ stack_position: [2] }).stackPosition,
    ).toBeNull();
    expect(readStackPlacement("nonsense")).toEqual({
      stackNumber: null,
      stackPosition: null,
    });
  });

  it("withdraws a proposal by number, with the revert flag on the body", async () => {
    apiMock.mockResolvedValueOnce({
      number: 4,
      closed: true,
      status: "withdrawn",
      restored: ["notes/a.md"],
      deleted: [],
      skipped_diverged: ["notes/b.md"],
      // The second reason a revert leaves a file alone: no reachable copy of
      // what it looked like before the share.
      skipped_reverts: ["notes/c.md"],
      repaired: true,
      // The rebuild allocated a new number; the old one never comes back.
      restacked: 43,
    });
    const receipt = await withdrawProposal("eng", 4, true);

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/sync/proposals/4/withdraw",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ revert: true }),
      }),
    );
    // The three file lists are read rather than passed through: they are how a
    // caller tells a withdraw that only closed a pull request from one that
    // moved files under every list on the screen.
    expect(receipt).toEqual({
      number: 4,
      closed: true,
      status: "withdrawn",
      restored: ["notes/a.md"],
      deleted: [],
      skippedDiverged: ["notes/b.md"],
      skippedReverts: ["notes/c.md"],
      repaired: true,
      restacked: 43,
    });
  });

  it("reads a repair that found too few survivors to be a stack", async () => {
    apiMock.mockResolvedValueOnce({
      number: 4,
      closed: true,
      repaired: true,
      // Null covers both "no repair happened" and "the survivors no longer
      // make a chain", so it is read together with `repaired` rather than
      // alone.
      restacked: null,
    });
    const receipt = await withdrawProposal("eng", 4, false);

    expect(receipt.repaired).toBe(true);
    expect(receipt.restacked).toBeNull();
  });

  it("reads a withdraw that moved nothing as having moved nothing", async () => {
    // The lists a plain withdraw leaves out entirely. None of them becomes
    // undefined, because the caller counts them to decide what to re-read.
    apiMock.mockResolvedValueOnce({ number: 4, closed: true });
    const receipt = await withdrawProposal("eng", 4, false);

    expect(receipt).toEqual({
      number: 4,
      closed: true,
      status: "withdrawn",
      restored: [],
      deleted: [],
      skippedDiverged: [],
      skippedReverts: [],
      repaired: false,
      restacked: null,
    });
  });

  it("reads one conflict's three sides, and keeps the id it asked by", async () => {
    apiMock.mockResolvedValueOnce({
      // The answer left the id out; the handle the resolve below is addressed
      // by is the one that was asked for.
      path: "notes/a.md",
      kind: "both_modified",
      base: "the shared start",
      local: "my version",
      upstream: null,
      note: "the upstream side is not UTF-8",
    });
    const detail = await fetchConflict("eng", "9f 3c");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/sync/conflicts/9f%203c",
    );
    expect(detail).toEqual({
      id: "9f 3c",
      path: "notes/a.md",
      kind: "both_modified",
      base: "the shared start",
      local: "my version",
      upstream: null,
      note: "the upstream side is not UTF-8",
    });
  });

  it("resolves one conflict by id, with the merged content when there is any", async () => {
    apiMock.mockResolvedValueOnce({ resolved: "notes/a.md", remaining: 0 });
    await resolveConflict("eng", "9f3c1ab0", "merged", "the settled text");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/sync/conflicts/9f3c1ab0/resolve",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          resolution: "merged",
          content: "the settled text",
        }),
      }),
    );

    apiMock.mockResolvedValueOnce({ resolved: "notes/a.md", remaining: 0 });
    await resolveConflict("eng", "9f3c1ab0", "mine");

    // No content to write, so no `content` key at all rather than a null the
    // server would have to read past.
    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/sync/conflicts/9f3c1ab0/resolve",
      expect.objectContaining({
        body: JSON.stringify({ resolution: "mine" }),
      }),
    );
  });

  it("pulls a team domain on the same path with a POST", async () => {
    apiMock.mockResolvedValueOnce({ domain: "eng", applied: 1 });
    await syncDomain("eng");

    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/sync",
      expect.objectContaining({ method: "POST" }),
    );
  });

  it("percent-encodes the archive download address", () => {
    expect(archiveDownloadUrl("a b")).toBe("/api/v1/domains/a%20b/archive");
  });

  it("previews an upload as zip bytes, not as JSON", async () => {
    const data = new ArrayBuffer(4);
    apiMock.mockResolvedValueOnce(PREVIEW_REPORT);
    const report = await previewArchive("eng", data);

    // The explicit content type is the whole point: the client only defaults
    // an unset one to JSON, and these bytes are not JSON.
    expect(apiMock).toHaveBeenLastCalledWith("/domains/eng/archive/preview", {
      method: "POST",
      body: data,
      headers: { "Content-Type": "application/zip" },
    });
    expect(report).toEqual({
      entries: [
        {
          path: "alpha.md",
          status: "invalid",
          permalink: null,
          reason: "the frontmatter is not YAML",
          findings: [
            {
              rule: "E002",
              severity: "error",
              message: "status is required",
              line: 3,
            },
          ],
        },
      ],
      newEntries: 0,
      collides: 0,
      written: 0,
      skipped: 0,
      invalid: 1,
      ignored: 0,
      filesLinked: 0,
      notTaken: [],
    });
  });

  it("reads the linked files and the links that were not taken", async () => {
    apiMock.mockResolvedValueOnce({
      ...PREVIEW_REPORT,
      files_linked: 2,
      not_taken: [
        { note: "report.pdf.md", target: "missing.png", reason: "missing" },
      ],
    });
    const report = await previewArchive("eng", new ArrayBuffer(4));
    expect(report.filesLinked).toBe(2);
    expect(report.notTaken).toEqual([
      { note: "report.pdf.md", target: "missing.png", reason: "missing" },
    ]);
  });

  it("carries the preview's own counters, and reads an absent one as none", async () => {
    const data = new ArrayBuffer(4);
    apiMock.mockResolvedValueOnce({
      ...PREVIEW_REPORT,
      new: 3,
      collides: 2,
    });
    const counted = await previewArchive("eng", data);
    // The wire key and the field a screen reads are spelled differently on
    // purpose, so the rename is part of what this pins.
    expect(counted.newEntries).toBe(3);
    expect(counted.collides).toBe(2);

    // An import's report tallies nothing under either key. Reading that as
    // none rather than as undefined is what keeps a counter line a number.
    const withoutCounters: Record<string, unknown> = { ...PREVIEW_REPORT };
    delete withoutCounters.new;
    delete withoutCounters.collides;
    apiMock.mockResolvedValueOnce(withoutCounters);
    const bare = await previewArchive("eng", data);
    expect(bare.newEntries).toBe(0);
    expect(bare.collides).toBe(0);
  });

  it("names the policy on the import only when it is not the default", async () => {
    const data = new ArrayBuffer(4);
    apiMock.mockResolvedValue({ ...PREVIEW_REPORT, dry_run: false });

    await importArchive("eng", data, "skip");
    expect(apiMock).toHaveBeenLastCalledWith("/domains/eng/archive/import", {
      method: "POST",
      body: data,
      headers: { "Content-Type": "application/zip" },
    });

    await importArchive("eng", data, "overwrite");
    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/archive/import?policy=overwrite",
      {
        method: "POST",
        body: data,
        headers: { "Content-Type": "application/zip" },
      },
    );
  });

  it("reads a rename's note, and null when there is none", async () => {
    const note =
      "The MANIFEST's frontmatter is in a form Crystalline cannot change key by key (such as {title: ...}), so its domain_name was left as it is; set it to 'platform' by hand.";
    apiMock.mockResolvedValueOnce({
      domain: "platform",
      previous: "eng",
      local_only: false,
      manifest_written: false,
      manifest_draft: false,
      note,
      rewritten: [],
      left_behind: [],
      aliases: ["eng"],
      shadows: [],
    });
    expect((await renameDomain("eng", "platform", false)).note).toBe(note);

    apiMock.mockResolvedValueOnce({ domain: "platform", previous: "eng" });
    expect((await renameDomain("eng", "platform", false)).note).toBeNull();
  });
});
describe("local changes", () => {
  it("reads the change list tolerantly", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      mode: "team",
      changes: [
        {
          path: "notes/a.md",
          kind: "modified",
          sha: "9f2c",
          size_before: 1204,
          size_after: 1388,
          binary: false,
          engram: { permalink: "notes/a", title: "A" },
        },
        {
          path: "logo.png",
          kind: "added",
          sha: "51ab",
          size_before: null,
          size_after: 20480,
          binary: true,
          engram: null,
        },
        {
          path: "notes/old.md",
          kind: "deleted",
          sha: null,
          size_before: 880,
          size_after: null,
        },
        // No path to address it by, so there is nothing a row could do.
        { kind: "modified" },
      ],
      skipped_large: [{ path: "big.mov", size: 9000000 }],
    });
    const list = await fetchLocalChanges("team notes");

    expect(apiMock).toHaveBeenLastCalledWith("/domains/team%20notes/changes");
    expect(list.mode).toBe("team");
    expect(list.changes).toEqual([
      {
        path: "notes/a.md",
        kind: "modified",
        sha: "9f2c",
        sizeBefore: 1204,
        sizeAfter: 1388,
        binary: false,
        engram: { permalink: "notes/a", title: "A" },
      },
      {
        path: "logo.png",
        kind: "added",
        sha: "51ab",
        sizeBefore: null,
        sizeAfter: 20480,
        binary: true,
        engram: null,
      },
      {
        path: "notes/old.md",
        kind: "deleted",
        sha: null,
        sizeBefore: 880,
        sizeAfter: null,
        binary: false,
        engram: null,
      },
    ]);
    expect(list.skippedLarge).toEqual([{ path: "big.mov", size: 9000000 }]);
  });

  it("reads one change with both sides, encoding the path per segment", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      path: "notes/a b.md",
      kind: "modified",
      sha: "9f2c",
      binary: false,
      size_before: 10,
      size_after: 12,
      base: "old\n",
      current: "new\n",
      too_large: false,
    });
    const detail = await fetchChange("eng", "notes/a b.md");

    // Per segment, so the path keeps its own slashes and loses its spaces.
    expect(apiMock).toHaveBeenLastCalledWith(
      "/domains/eng/changes/notes/a%20b.md",
    );
    expect(detail.base).toBe("old\n");
    expect(detail.current).toBe("new\n");
    expect(detail.tooLarge).toBe(false);

    apiMock.mockResolvedValueOnce({
      path: "big.md",
      kind: "modified",
      too_large: true,
    });
    const big = await fetchChange("eng", "big.md");

    expect(big.tooLarge).toBe(true);
    expect(big.base).toBeNull();
  });

  it("posts the targets and reads the receipt", async () => {
    apiMock.mockResolvedValueOnce({
      domain: "eng",
      restored: ["notes/a.md"],
      deleted: [],
      cleared: [{ path: "d.md", kind: "added" }],
      refused: [
        { path: "b.md", reason: "changed_since" },
        { path: "c.md", reason: "no_base_copy", detail: "fetch_failed" },
        { path: "e.md", reason: "share_pending", proposal: 7 },
      ],
      reindexed: 1,
    });
    const receipt = await discardChanges("eng", [
      { path: "notes/a.md", sha: "9f2c" },
      { path: "gone.md", sha: null },
    ]);

    expect(apiMock).toHaveBeenLastCalledWith("/domains/eng/changes/discard", {
      method: "POST",
      body: JSON.stringify({
        paths: [
          { path: "notes/a.md", sha: "9f2c" },
          { path: "gone.md", sha: null },
        ],
      }),
    });
    expect(receipt).toEqual({
      restored: ["notes/a.md"],
      deleted: [],
      cleared: [{ path: "d.md", kind: "added" }],
      refused: [
        { path: "b.md", reason: "changed_since" },
        { path: "c.md", reason: "no_base_copy", detail: "fetch_failed" },
        { path: "e.md", reason: "share_pending", proposal: 7 },
      ],
      reindexed: 1,
    });

    // An answer carrying none of it is an empty receipt rather than a throw.
    expect(readDiscardReceipt(null)).toEqual({
      restored: [],
      deleted: [],
      cleared: [],
      refused: [],
      reindexed: 0,
    });
  });

  it("names every refusal reason in words", () => {
    expect(refusalSentence("changed_since")).toBe("Changed since you looked.");
    expect(refusalSentence("not_a_change")).toBe(
      "Already matches the team's copy.",
    );
    expect(refusalSentence("no_base_copy")).toBe(
      "The team's copy of this file is missing on this machine, so it cannot be put back.",
    );
    expect(refusalSentence("no_base_copy", "not_fetched")).toBe(
      "The proposal's copy of this file is not on this machine, and there is no GitHub connection to fetch it. Connect GitHub, then try again.",
    );
    expect(refusalSentence("no_base_copy", "fetch_failed")).toBe(
      "The proposal's copy of this file is not on this machine and could not be fetched from GitHub. Try again when you are online.",
    );
    expect(refusalSentence("no_base_copy", "something_new")).toBe(
      "The content this file goes back to is not at hand, so it cannot be put back.",
    );
    expect(refusalSentence("no_base_copy", "no_blob_recorded")).toBe(
      "This proposal was shared by an older version and keeps no copy of this file. Withdraw the proposal to undo it.",
    );
    expect(refusalSentence("no_base_copy", "digest_mismatch")).toBe(
      "The proposal's copy of this file on GitHub does not match what was shared. Nothing was changed.",
    );
    expect(refusalSentence("share_pending", undefined, 7)).toBe(
      "The last share into proposal #7 did not finish. Share into it again, then discard this file.",
    );
    expect(refusalSentence("share_pending")).toBe(
      "The last share into this file's proposal did not finish. Share into it again, then discard this file.",
    );
    expect(refusalSentence("unknown_path")).toBe(
      "Not among this domain's unshared changes.",
    );
    expect(refusalSentence("open_in_editor")).toBe("Close the editor first.");
    expect(refusalSentence("something_else")).toBe("Refused: something_else.");
  });

  it("the share plan carries sha per change", async () => {
    apiMock.mockResolvedValueOnce({
      action: "create",
      effective_title: "t",
      changes: [
        { path: "a.md", kind: "added", sha: "51ab" },
        { path: "d.md", kind: "deleted", sha: null },
        // An older server names no digest, which discards the same way a
        // deletion does: by whatever the list shows now.
        { path: "old.md", kind: "modified" },
      ],
    });
    const plan = await fetchShareChanges("eng");

    expect(plan.changes.map((c) => c.sha)).toEqual(["51ab", null, null]);
  });
});
