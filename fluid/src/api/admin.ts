/**
 * The admin surface: the GitHub connection, the domain lifecycle, a team
 * domain's sync state and the archive round trip.
 *
 * Constants, types and fetchers only - no components - so a screen importing a
 * query key does not drag a module fast refresh has to give up on.
 *
 * Two reading styles live here, and which one applies is decided by the
 * document rather than by taste: the GitHub status and the archive report are
 * real schemas, so they are typed from the generated `components` through the
 * aliases in `model.ts`, while the domain registration report, the
 * unregistration receipt and the sync status are the engine's own JSON passed
 * through unchanged (the API answers with one payload rather than two shapes
 * that drift), so they are read field by field the way `domains.ts` reads its
 * listing. Everything a screen sees is camelCase; the snake_case stops here.
 */

import {
  API_BASE,
  ApiProblem,
  api,
  encodePermalink,
  encodeSegment,
} from "./client";
import {
  asArray,
  asNumber,
  asNumbers,
  asObject,
  asString,
  asStrings,
} from "./json";
import type {
  ArchiveReport as ArchiveReportWire,
  CreateDomainWireBody,
  GithubAppManifestResponse,
  GithubIdentityResponse,
  GithubLinkResponse,
  GithubStatusResponse,
  GithubUnlinkResponse,
  RenameWireBody,
  StartGithubLinkResponse,
} from "./model";

/**
 * The bytes of an archive are announced as what they are.
 *
 * `client.ts` only defaults an UNSET content type to `application/json`, so
 * this header is what keeps a zip from being announced as JSON - and the
 * server refuses anything else on these two routes.
 */
const ZIP_HEADERS = { "Content-Type": "application/zip" };

/** The half of a running device flow a browser has to show. */
export interface GithubPending {
  /** The short code the user types in at {@link GithubPending.verificationUrl}. */
  userCode: string;
  /** Where the user confirms the code. */
  verificationUrl: string;
  /** How many seconds from the flow's start the code stays valid. */
  expiresInSecs: number;
}

/**
 * The GitHub connection, as the settings screen renders and polls it. No token
 * material, ever: only whether the feature is on, whether a credential is on
 * file, whose it is and where it lives.
 */
export interface GithubStatus {
  /** Whether the feature is on at all: team tools and origin polling. */
  enabled: boolean;
  /** Whether a credential is on file for this instance. */
  connected: boolean;
  /** The account login, when connected. */
  user: string | null;
  /** `keyring`, `file` or `environment`; null when disconnected. */
  tokenStore: string | null;
  /** A device flow waiting for the browser side, or null when none runs. */
  pending: GithubPending | null;
  /**
   * A finished flow's failure, in the server's words. Reported on exactly one
   * status read after the flow ends, then cleared.
   */
  error: string | null;
  /** The instance's GitHub App, or null when none is configured. */
  app: GithubApp | null;
  /** Whose identity shares run on, the mode in effect, when the server says. */
  shareIdentity: string | null;
  /** Whether that mode is the default rather than the setting. */
  shareIdentityDefault: boolean;
}

/** The instance's GitHub App. No secret: the server sends none. */
export interface GithubApp {
  /** The numeric App id, when the App could be read. */
  appId: number | null;
  /** The App's slug, when known. */
  slug: string | null;
  /** `keyring`, `file` or `environment`. */
  source: string | null;
  /** The App's client id (not a secret), when the App could be read. */
  clientId: string | null;
  /** Whether the App has a client secret. Only whether, never the secret. */
  clientSecretSet: boolean;
  /** Whether the App has a webhook secret. Only whether. */
  webhookSecretSet: boolean;
  /** Where an owner installs the App, when it is usable and its slug known. */
  installUrl: string | null;
  /** Why the App cannot be used, in the server's words. */
  error: string | null;
  /** A saved App is still being loaded; nothing else is known yet. */
  loading: boolean;
}

/** The cache key of the GitHub connection. */
export const GITHUB_STATUS_KEY = ["settings", "github"] as const;

/**
 * Read a status payload, whatever arrived.
 *
 * Defensive rather than cast even though the schema is real, because this one
 * is also the device flow's poll: it is read on a timer while a background
 * flow finishes, and a field that is briefly missing should leave the screen
 * saying "not connected" rather than throwing inside a render.
 */
export function readGithubStatus(payload: unknown): GithubStatus {
  const record = asObject(payload);
  return {
    enabled: record?.enabled === true,
    connected: record?.connected === true,
    user: asString(record?.user),
    tokenStore: asString(record?.token_store),
    pending: readPending(record?.pending),
    error: asString(record?.error),
    app: readApp(record?.app),
    shareIdentity: asString(record?.share_identity),
    shareIdentityDefault: record?.share_identity_default === true,
  };
}

/** The App block, or null when the instance has no App. */
function readApp(value: unknown): GithubApp | null {
  const record = asObject(value);
  if (record === null) {
    return null;
  }
  return {
    appId: asNumber(record.app_id),
    slug: asString(record.slug),
    source: asString(record.source),
    clientId: asString(record.client_id),
    clientSecretSet: record.client_secret_set === true,
    webhookSecretSet: record.webhook_secret_set === true,
    installUrl: asString(record.install_url),
    error: asString(record.error),
    loading: record.loading === true,
  };
}

/** The pending block, or null when there is no flow to show. */
function readPending(value: unknown): GithubPending | null {
  const record = asObject(value);
  const userCode = asString(record?.user_code);
  const verificationUrl = asString(record?.verification_url);
  // Both halves or nothing: a code with nowhere to type it, or a place with no
  // code, is not something to put in front of somebody.
  if (userCode === null || verificationUrl === null) {
    return null;
  }
  return {
    userCode,
    verificationUrl,
    expiresInSecs: asNumber(record?.expires_in_secs) ?? 0,
  };
}

/** The connection as it stands. Also the device flow's poll. */
export async function fetchGithubStatus(): Promise<GithubStatus> {
  return readGithubStatus(await api<GithubStatusResponse>("/settings/github"));
}

/** Start a device-code sign-in, or report the one already running. */
export async function startGithubConnect(): Promise<GithubStatus> {
  return readGithubStatus(
    await api<GithubStatusResponse>("/settings/github/connect", {
      method: "POST",
    }),
  );
}

/**
 * Connect with a personal access token.
 *
 * The token goes out in this one body and is held nowhere: the answer is the
 * same token-material-free status every other verb here returns, and the
 * caller's own copy is a field of a form that clears itself.
 */
export async function submitGithubToken(token: string): Promise<GithubStatus> {
  return readGithubStatus(
    await api<GithubStatusResponse>("/settings/github/token", {
      method: "POST",
      body: JSON.stringify({ token }),
    }),
  );
}

/** The form that creates the instance's GitHub App on GitHub. */
export interface GithubAppManifestForm {
  /** GitHub's new-App page, carrying the state. */
  postUrl: string;
  /** The manifest, posted JSON-encoded as the field `manifest`. */
  manifest: unknown;
}

/**
 * Ask for the manifest form. `org` names the organization the App is made
 * for; without it the App belongs to the admin's own GitHub account.
 */
export async function startGithubAppManifest(
  org: string | null,
): Promise<GithubAppManifestForm> {
  const answer = await api<GithubAppManifestResponse>(
    "/settings/github/app/manifest",
    {
      method: "POST",
      body: JSON.stringify(org === null ? {} : { org }),
    },
  );
  return { postUrl: answer.post_url, manifest: answer.manifest };
}

/**
 * Send the browser to GitHub with the manifest: a real form POST, the only
 * way GitHub's new-App page takes one. The page is left for GitHub's, so
 * nothing runs after this.
 */
export function postGithubAppManifest(form: GithubAppManifestForm): void {
  const element = document.createElement("form");
  element.method = "post";
  element.action = form.postUrl;
  element.hidden = true;
  const field = document.createElement("input");
  field.type = "hidden";
  field.name = "manifest";
  field.value = JSON.stringify(form.manifest);
  element.appendChild(field);
  document.body.appendChild(element);
  element.submit();
}

/** Forget the stored credential. Leaves the feature itself switched on. */
export async function disconnectGithub(): Promise<GithubStatus> {
  return readGithubStatus(
    await api<GithubStatusResponse>("/settings/github", { method: "DELETE" }),
  );
}

/**
 * What a peek at a GitHub repository's MANIFEST reports, before anything is
 * registered.
 */
export interface GithubDomainNamePeek {
  /**
   * The MANIFEST's own `domain_name`, or null when it declares none, is
   * missing, or could not be read - the create dialog falls back to
   * {@link GithubDomainNamePeek.defaultName} in every one of those cases,
   * exactly as a nameless create itself does.
   */
  domainName: string | null;
  /** The repository's own name segment, the fallback a nameless create takes. */
  defaultName: string;
}

/**
 * Peek at the name a repository's MANIFEST declares, without registering
 * anything: `GET /api/v1/github/domain-name`, admin only and read-only, the
 * same gate a `github`-mode create is under.
 *
 * Not typed from the generated `components`: the route's 200 schema is an
 * open object in the OpenAPI snapshot (an example, no shape), so this reads
 * the two fields it actually promises the way the engine's own untyped JSON
 * answers elsewhere in this file are read.
 */
export async function fetchGithubDomainNamePeek({
  repo,
  branch,
  path,
}: {
  repo: string;
  branch: string;
  path: string;
}): Promise<GithubDomainNamePeek> {
  const query = new URLSearchParams({ repo });
  // Left out when empty, the way every other optional field on this surface
  // is: an absent field is "the repository's own default", and an empty one
  // would be this app answering for it.
  if (branch !== "") {
    query.set("branch", branch);
  }
  if (path !== "") {
    query.set("path", path);
  }
  const record = asObject(
    await api<unknown>(`/github/domain-name?${query.toString()}`),
  );
  return {
    domainName: asString(record?.domain_name),
    defaultName: asString(record?.default_name) ?? "",
  };
}

/**
 * One account's own GitHub identity, as the profile card renders and polls it.
 *
 * The instance connection's personal counterpart, and the same promise holds:
 * no token material, ever. Only whose identity it is, whether a credential is
 * on file, the login it authenticated as, since when and where it lives.
 */
export interface GithubIdentity {
  /** The account it belongs to, which is always the caller's own. */
  account: string;
  /** Whether a personal credential is on file for that account. */
  connected: boolean;
  /** The GitHub login it authenticated as, when connected. */
  login: string | null;
  /** When the credential was stored, RFC 3339; null when disconnected. */
  connectedAt: string | null;
  /**
   * `keyring` or `file`; null when disconnected. Never `environment`: the
   * environment supplies the machine's credential and never a personal one.
   */
  tokenStore: string | null;
  /** This account's device flow waiting for the browser side, or null. */
  pending: GithubPending | null;
  /**
   * This account's finished flow's failure, in the server's words. Reported on
   * exactly one read after the flow ends, then cleared.
   */
  error: string | null;
  /**
   * Only on a disconnect that unlinked through the GitHub App and could not
   * revoke the token at GitHub, in the server's words; null otherwise.
   */
  warning: string | null;
}

/**
 * The cache key of the caller's own GitHub identity, and the third key in this
 * app that sits outside the `["domains", ...]` family.
 *
 * A personal credential is not domain content: react-query invalidates by
 * prefix, and an identity filed under `["domains"]` would be re-read by every
 * bulk domain invalidation in the app - including the ones a share fires on its
 * way out, which is precisely when this card is being watched. It is not the
 * instance connection's key either: the two are different credentials with
 * different lifetimes, and a disconnect on one must not blank the other's card.
 */
export const MY_GITHUB_IDENTITY_KEY = ["me-github-identity"] as const;

/**
 * Read an identity payload, whatever arrived.
 *
 * Defensive rather than cast, for the reason {@link readGithubStatus} is: this
 * one is also the device flow's poll, read on a timer while a background flow
 * finishes, and a field that is briefly missing should leave the card saying
 * "not connected" rather than throwing inside a render.
 */
export function readMyGithubIdentity(payload: unknown): GithubIdentity {
  const record = asObject(payload);
  return {
    account: asString(record?.account) ?? "",
    connected: record?.connected === true,
    login: asString(record?.login),
    connectedAt: asString(record?.connected_at),
    tokenStore: asString(record?.token_store),
    pending: readPending(record?.pending),
    error: asString(record?.error),
    warning: asString(record?.warning),
  };
}

/**
 * The caller's own identity as it stands. Also the device flow's poll: the
 * flow finishes in another window, so there is no event to wait for.
 *
 * No account in the path, because the session already names one: this surface
 * manages the caller's own credential and no one else's.
 */
export async function fetchMyGithubIdentity(): Promise<GithubIdentity> {
  return readMyGithubIdentity(
    await api<GithubIdentityResponse>("/me/github-identity"),
  );
}

/**
 * Start a device-code sign-in for the caller's own identity.
 *
 * A second call from the same account reports the code already outstanding, so
 * a double press is safe; one made while ANOTHER identity's sign-in is in
 * flight is refused 409, which is the server's sentence to show as it stands.
 */
export async function startMyGithubIdentityDevice(): Promise<GithubIdentity> {
  return readMyGithubIdentity(
    await api<GithubIdentityResponse>("/me/github-identity/connect", {
      method: "POST",
    }),
  );
}

/**
 * Connect the caller's own identity with a personal access token.
 *
 * `PUT`, unlike the instance surface's `POST`: this replaces the caller's one
 * identity rather than adding to a collection, so re-pasting a token is the
 * same request twice with the same result. The token goes out in this one body
 * and is held nowhere - the answer is the same token-material-free identity
 * every other verb here returns.
 */
export async function connectMyGithubIdentityToken(
  token: string,
): Promise<GithubIdentity> {
  return readMyGithubIdentity(
    await api<GithubIdentityResponse>("/me/github-identity/token", {
      method: "PUT",
      body: JSON.stringify({ token }),
    }),
  );
}

/**
 * Forget the caller's own credential. Idempotent, and the instance connection
 * is untouched: each credential lives in its own store entry.
 */
export async function disconnectMyGithubIdentity(): Promise<GithubIdentity> {
  return readMyGithubIdentity(
    await api<GithubIdentityResponse>("/me/github-identity", {
      method: "DELETE",
    }),
  );
}

/**
 * The caller's link to a GitHub account through the instance's GitHub App, as
 * the profile card renders it. No token material, ever.
 */
export interface GithubLink {
  /** Whether this instance has a GitHub App to link through at all. */
  appConfigured: boolean;
  /** Whether the account is linked. */
  linked: boolean;
  /** The GitHub login last seen for the linked account. */
  login: string | null;
  /** When the link was made, RFC 3339. */
  linkedAt: string | null;
  /** False once GitHub no longer takes the link's token; linking again fixes it. */
  tokenLive: boolean;
  /** A link device flow started from the command line, waiting for its browser half. */
  pending: GithubPending | null;
  /** That device flow's failure, in the server's words, reported once. */
  error: string | null;
  /**
   * Whose identity shares run on, the mode in effect: `instance`, `personal`,
   * or null from an older server, which draws today's card.
   */
  shareIdentity: string | null;
}

/**
 * The cache key of the caller's own GitHub link. Its own key, beside the
 * identity's: the two are read by the same card but answer different routes.
 */
export const MY_GITHUB_LINK_KEY = ["me-github-link"] as const;

/**
 * Read a link payload, whatever arrived. Defensive for the reason
 * {@link readMyGithubIdentity} is: a missing field leaves the card on "no App"
 * or "not linked" rather than throwing inside a render.
 */
export function readMyGithubLink(payload: unknown): GithubLink {
  const record = asObject(payload);
  return {
    appConfigured: record?.app_configured === true,
    linked: record?.linked === true,
    login: asString(record?.login),
    linkedAt: asString(record?.linked_at),
    tokenLive: record?.token_live === true,
    pending: readPending(record?.pending),
    error: asString(record?.error),
    shareIdentity: asString(record?.share_identity),
  };
}

/** The caller's own link, and whether there is an App to link through. */
export async function fetchMyGithubLink(): Promise<GithubLink> {
  return readMyGithubLink(await api<GithubLinkResponse>("/me/github-link"));
}

/**
 * Start linking through the App's web flow: answers GitHub's authorize url,
 * which the page navigates the whole browser to.
 */
export async function startMyGithubLink(): Promise<string> {
  const started = await api<StartGithubLinkResponse>("/me/github-link/start", {
    method: "POST",
  });
  return started.authorize_url;
}

/**
 * Unlink the caller's own account. Answers the server's warning when GitHub
 * could not revoke the token, else null.
 */
export async function unlinkMyGithubLink(): Promise<string | null> {
  const answer = await api<GithubUnlinkResponse>("/me/github-link", {
    method: "DELETE",
  });
  return asString(asObject(answer)?.warning);
}

/** Which of the three kinds of domain is being registered. */
export type DomainMode = "local" | "virtual" | "github";

/**
 * A domain to register. Every field but `mode` belongs to one of the modes:
 * a local or virtual domain is named, a team domain names a repository.
 * `private` applies to every mode alike: it registers the domain private and
 * owned by the creating account instead of shared with the whole instance.
 */
export interface CreateDomainBody {
  mode: DomainMode;
  name?: string;
  repo?: string;
  branch?: string;
  path?: string;
  // Indexed off the generated schema rather than hand-typed `boolean`: the
  // `const wire: CreateDomainWireBody = body` check below already catches a
  // required field going missing or changing shape, but not this one being
  // dropped from the schema outright (an excess optional field on a
  // variable, as opposed to an object literal, is not flagged). Indexing it
  // is what turns that removal into a compile error here too.
  private?: NonNullable<CreateDomainWireBody["private"]>;
  /** Who may read a team domain on an instance with a GitHub App. */
  readers?: Readers;
}

/**
 * Who may read a team domain whose access follows GitHub: everyone signed in,
 * or only the people with access to the repository on GitHub. The generated
 * schema's own enum.
 */
export type Readers = NonNullable<CreateDomainWireBody["readers"]>;

/** What a registration reports back: the name it took, and where it landed. */
export interface CreatedDomain {
  domain: string;
  /** The folder a local domain was created in; null for a virtual one. */
  root: string | null;
}

/** Register a domain: a local folder, a virtual one, or a GitHub team domain. */
export async function createDomain(
  body: CreateDomainBody,
): Promise<CreatedDomain> {
  // Checked against the generated schema on the way out, so a field this app
  // invents cannot reach a server that would refuse it.
  const wire: CreateDomainWireBody = body;
  const report = asObject(
    await api<unknown>("/domains", {
      method: "POST",
      body: JSON.stringify(wire),
    }),
  );
  return {
    // The report names the domain, including the one case the request did not:
    // a team domain defaults its name to the repository's.
    domain: asString(report?.domain) ?? body.name ?? "",
    root: asString(report?.root),
  };
}

/** What an unregistration leaves behind, so a screen can say it out loud. */
export interface UnregisterReceipt {
  /** Whether the domain's files are still on disk. False for a virtual one. */
  filesKept: boolean;
  /** How many co-editing rooms were saved and closed on the way out. */
  roomsClosed: number;
}

/**
 * Unregister a domain. Files on disk are never touched.
 *
 * `purge` confirms the one case where something IS deleted: a virtual domain's
 * engrams live in the database and go with it, and the server refuses that
 * removal (409) unless the request says the loss was intended. The rule is the
 * engine's rather than this client's - the same route now serves a private
 * domain's owner, not only an admin - so this passes what the confirmation
 * collected instead of deciding anything.
 */
export async function unregisterDomain(
  name: string,
  purge = false,
): Promise<UnregisterReceipt> {
  const query = purge ? "?purge=true" : "";
  const report = asObject(
    await api<unknown>(`/domains/${encodeSegment(name)}${query}`, {
      method: "DELETE",
    }),
  );
  return {
    filesKept: report?.files_kept === true,
    roomsClosed: asNumber(report?.rooms_closed) ?? 0,
  };
}

/** The engrams and references a rename's relink step rewrote in one domain. */
export interface RenameRewritten {
  domain: string;
  engrams: number;
  references: number;
}

/**
 * One engram a rename's relink step found and did not respell: in a domain
 * the caller could only read, or one whose rewrite failed.
 */
export interface RenameLeftBehind {
  domain: string;
  path: string;
  references: number;
  /** Why it was left, when the server said; null otherwise. */
  reason: string | null;
}

/**
 * What renaming a domain reports back: the engine's own JSON, read the way
 * every domain lifecycle report here is - field by field, since the OpenAPI
 * document types it opaque.
 */
export interface RenameReport {
  /** The domain's new name. */
  domain: string;
  /** The domain's name before this rename. */
  previous: string;
  /** Whether this machine's own records moved and nothing else did. */
  localOnly: boolean;
  /** Whether the MANIFEST was written with the new name. */
  manifestWritten: boolean;
  /** Whether the MANIFEST write is a draft still waiting to be shared. */
  manifestDraft: boolean;
  /**
   * What the engine says a person still has to do, shown as given: a MANIFEST
   * it could not change key by key, or a name another domain answered to.
   * Null when there is nothing to say.
   */
  note: string | null;
  rewritten: RenameRewritten[];
  leftBehind: RenameLeftBehind[];
  /** Every former name this domain now answers to as well as its new one. */
  aliases: string[];
  /** Every domain whose own local name already held the new name. */
  shadows: string[];
}

function readRenameRewritten(value: unknown): RenameRewritten | null {
  const record = asObject(value);
  const domain = asString(record?.domain);
  if (domain === null) {
    return null;
  }
  return {
    domain,
    engrams: asNumber(record?.engrams) ?? 0,
    references: asNumber(record?.references) ?? 0,
  };
}

function readRenameLeftBehind(value: unknown): RenameLeftBehind | null {
  const record = asObject(value);
  const domain = asString(record?.domain);
  const path = asString(record?.path);
  if (domain === null || path === null) {
    return null;
  }
  return {
    domain,
    path,
    references: asNumber(record?.references) ?? 0,
    reason: asString(record?.reason),
  };
}

/**
 * Rename a domain: on this machine only (`localOnly`), or everywhere the
 * caller can write - the MANIFEST included, with every link that spelled any
 * of its former names respelled in the domains reached.
 */
export async function renameDomain(
  domain: string,
  name: string,
  localOnly: boolean,
): Promise<RenameReport> {
  // Both fields always, unlike `CreateDomainBody`'s left-out-when-false
  // `private`: `local_only` is not a default the server picks for itself
  // here, it is the one choice this whole dialog exists to ask, so the
  // request says what was chosen either way rather than a bare `name`
  // reading as a silent "no" on this one.
  const wire: RenameWireBody = { name, local_only: localOnly };
  const report = asObject(
    await api<unknown>(`/domains/${encodeSegment(domain)}/rename`, {
      method: "POST",
      body: JSON.stringify(wire),
    }),
  );
  return {
    domain: asString(report?.domain) ?? name,
    previous: asString(report?.previous) ?? domain,
    localOnly: report?.local_only === true,
    manifestWritten: report?.manifest_written === true,
    manifestDraft: report?.manifest_draft === true,
    note: asString(report?.note),
    rewritten: asArray(report?.rewritten)
      .map(readRenameRewritten)
      .filter((row): row is RenameRewritten => row !== null),
    leftBehind: asArray(report?.left_behind)
      .map(readRenameLeftBehind)
      .filter((row): row is RenameLeftBehind => row !== null),
    aliases: asStrings(report?.aliases),
    shadows: asStrings(report?.shadows),
  };
}

/** What finishing a rename the MANIFEST made did to the links. */
export interface ManifestRenameResult {
  /** The name the MANIFEST declared before. */
  from: string;
  /** The name the MANIFEST declares now. */
  to: string;
  rewritten: RenameRewritten[];
  leftBehind: RenameLeftBehind[];
}

/**
 * Finish a rename the domain's MANIFEST made: respell the links that still
 * use the old name. The route answers `{domain, from, to, rewritten,
 * left_behind}`; the domain keeps its name on this machine.
 */
export async function finishManifestRename(
  domain: string,
): Promise<ManifestRenameResult> {
  const report = asObject(
    await api<unknown>(`/domains/${encodeSegment(domain)}/rename/finish`, {
      method: "POST",
    }),
  );
  return {
    from: asString(report?.from) ?? domain,
    to: asString(report?.to) ?? domain,
    rewritten: asArray(report?.rewritten)
      .map(readRenameRewritten)
      .filter((row): row is RenameRewritten => row !== null),
    leftBehind: asArray(report?.left_behind)
      .map(readRenameLeftBehind)
      .filter((row): row is RenameLeftBehind => row !== null),
  };
}

/** Close the rename question and leave every link as it is. */
export async function keepManifestRename(domain: string): Promise<void> {
  await api<unknown>(`/domains/${encodeSegment(domain)}/rename/keep`, {
    method: "POST",
  });
}

/**
 * Where a rename's own report waits for the domain page it lands on to read
 * it once, keyed by the domain's new name.
 *
 * Not the navigation's own `location.state`: a screen this app's own
 * old-address redirect might also send a competing, state-less navigation
 * to (see `RenameDomainDialog`'s module doc) would otherwise have a real
 * chance of winning that race and dropping the report on the floor. A slot
 * in the query cache has no such race - whichever navigation actually lands
 * the reader on this domain's page, the report is still sitting here for it
 * to read and clear.
 */
export function renameReportKey(domain: string): readonly unknown[] {
  return ["rename-report", domain] as const;
}

/** One comment or review left on a proposal, in the forge's own words. */
export interface ProposalFeedback {
  /** The commenting account's login. */
  author: string;
  body: string;
  /** The file an inline comment is anchored to; null for the other channels. */
  path: string | null;
  /** The line an inline comment is anchored to; null for the other channels. */
  line: number | null;
  submittedAt: string | null;
  /** `review`, `review_comment` or `comment`. */
  kind: string;
}

/** One proposal on the origin, whichever list it arrived in. */
export interface SyncProposal {
  number: number;
  url: string;
  title: string;
  /** Lowercased: `open`, `merged`, `declined` or `withdrawn`. */
  status: string;
  /** `approved`, `changes_requested` or `commented`; null when unreviewed. */
  reviewState: string | null;
  /** Whether a reviewer moved the proposal branch out from under this copy. */
  amendedUpstream: boolean;
  feedback: ProposalFeedback[];
  updatedAt: string | null;
  /**
   * The GitHub login the share that wrote this acted as, or null when nobody
   * is named.
   *
   * Null twice over: a proposal shared before the engine recorded this carries
   * nothing, and so does one shared by a credential with no login to name. A
   * row says who owns a layer where there is an answer and says nothing where
   * there is not - a chain's layers can belong to different people, and a
   * blank is never worth a guess.
   */
  authorLogin: string | null;
}

/** One file a pull could not merge, as the status report lists it. */
export interface SyncConflict {
  id: string;
  path: string;
  kind: string;
  detectedAt: string | null;
}

/** Where a team domain stands relative to its GitHub origin. */
/**
 * One actor's unshared drafts in a reviewing domain: a name and a count.
 *
 * Never a path and never a line of the work. A draft is unshared by definition
 * - its author has not decided it is ready - so what a coordination view is
 * allowed to say is that somebody is holding something and how much.
 */
export interface DraftHolder {
  /** Whose drafts these are. */
  actor: string;
  /** The display name of `actor`, when it is an account with one. */
  display?: string | null;
  /** How many they hold, deletions included. */
  entries: number;
}

export interface SyncStatus {
  repo: string;
  branch: string | null;
  lastChecked: string | null;
  /** Unshared local work, as a count. */
  localChanges: number;
  /**
   * How much of that work this session's own account last wrote, or null when
   * the report did not say - an older server, a request with no session
   * account, a domain whose origin state could not be read.
   *
   * Null and zero are different sentences and are kept apart on purpose: zero
   * is "none of this is yours", which a surface can say out loud, while null is
   * "nobody was asked", which it must not turn into either answer. Last-writer
   * provenance rather than authorship: it counts the files this account wrote
   * the current revision of.
   */
  ownedChanges: number | null;
  /** Proposals still open on the origin, as a count. */
  openProposals: number;
  /** Proposals the team turned down, as a count. */
  declinedProposals: number;
  /** Files a pull could not merge and somebody has to settle, as a count. */
  conflicts: number;
  /**
   * Whether this domain reviews changes before they land.
   *
   * Read from the presence of the count below rather than from a flag of its
   * own, because that is how the server says it: a domain that takes changes
   * directly sends neither draft key at all, since nobody can draft there.
   */
  reviewing: boolean;
  /**
   * How many drafts this session's own account is holding here, or null when
   * the server could not count them.
   *
   * Null and zero are different sentences, as they are for `ownedChanges`
   * beside this: zero is "you are holding nothing here" and null is "this could
   * not be read", and only one of them is safe to act on.
   */
  myDrafts: number | null;
  /**
   * Who is drafting here and how much, or null when this caller was not sent
   * it.
   *
   * The presence of the key is the server's answer to whether this caller may
   * see who else is holding work - the domain's owner, or an instance admin -
   * so nothing on this side works that out. Null is "not sent", which draws
   * nothing; an empty array is "nobody is drafting here", which is a fact.
   */
  drafts: DraftHolder[] | null;
  /** Whether the origin is ahead, or null when the probe could not say. */
  behind: boolean | null;
  /**
   * Why the live origin check failed, in the server's own words, or null when
   * it succeeded or was never attempted.
   *
   * The engine answers this call rather than failing it when the probe cannot
   * reach GitHub - offline, rate limited, an expired connection - by retrying
   * with no probe at all, so every other field above is then local state
   * alone: true about this copy, and possibly days behind the origin. A card
   * that shows those numbers without showing this shows stale facts as fresh.
   */
  probeError: string | null;
  /**
   * Which kind of origin this is, in the server's own word, or null when the
   * report did not say. Only `github` exists today, and the route sets it
   * because a client looking at a sync card has to know what it is looking at
   * without inferring it from the fields that happen to be filled in.
   */
  mode: string | null;
  /**
   * Whether this instance has a GitHub credential on file, or null when the
   * report carried no connection block at all.
   *
   * The three states are three different sentences, which is why this is not a
   * boolean: `false` is "connect GitHub and this starts working", and it is an
   * answer the status route goes out of its way to give rather than refusing
   * over. `null` is "this report does not say", and a card that read it as
   * `false` would tell somebody to connect what is already connected.
   */
  connected: boolean | null;
  /**
   * The open and the declined proposals as themselves, in that order, for the
   * card that draws a row per proposal.
   *
   * One list rather than two, because a row says which it is: the status a
   * proposal carries is what tells an open one from a turned-down one, and
   * splitting them here would only make every screen join them again. Empty
   * when the report counted its proposals instead of embedding them, which is
   * what the counts above are read out of.
   */
  proposals: SyncProposal[];
  /**
   * The conflicts as themselves, for the screen that settles them. Empty when
   * the report carried a count, or a list of bare paths with no id to address
   * a conflict by.
   */
  conflictList: SyncConflict[];
  /**
   * The chain's own number on the forge, or null when nothing is stacked.
   *
   * Never the gate on whether there is a chain to draw: on the stacked path
   * this is null for as long as the call that groups the layers on the forge
   * has not landed, and a screen that keyed off it would print "stack #null"
   * over a chain that is perfectly real. {@link SyncStatus.stackLinkPending}
   * is what that state says out loud.
   */
  stackNumber: number | null;
  /**
   * The declined layers still carrying open layers above them, by number.
   *
   * Empty when the chain is sound, and the one stack fact a screen must not
   * hide: a wedged chain cannot grow until one of these is withdrawn or the
   * chain is repaired, and the number is what either verb is addressed by.
   */
  stackWedged: number[];
  /** A rebuild left half-done, which the next share or withdraw finishes. */
  repairPending: boolean;
  /** Every layer exists, but they are not grouped on the forge yet. */
  stackLinkPending: boolean;
  /**
   * Share branches kept on the forge instead of deleted: a merged, declined
   * or withdrawn share's branch that an open pull request is based on or
   * comes from, one whose pull request cannot move because its target is
   * gone, one GitHub refused to delete, or one a waiting move still needs.
   * Each carries the sentence to show, the forge's reason and what kept it.
   * Empty when nothing is kept, or from an older server.
   */
  keptBranches: KeptBranch[];
  /**
   * Whose credential a write to this origin goes out on: `instance` for the
   * one machine credential, `personal` for the acting person's own. Null when
   * the report did not say.
   *
   * The mode only, never the credential itself. In the browser the acting
   * person is the SESSION, so this says which QUESTION to ask and
   * `/me/github-identity` answers it: a dialog in personal mode asks whether
   * this session has an identity, and one in instance mode asks nothing at
   * all. Anything that is not the word `personal` leaves a dialog exactly as
   * it was, which is what keeps an older report drawing the dialog it always
   * drew.
   */
  shareIdentity: string | null;
  /**
   * How the domain shares, from its MANIFEST: `direct` commits straight to
   * the branch, `proposal` opens one for review. Anything else - an older
   * server - reads as `proposal`, today's behaviour.
   */
  sharing: "proposal" | "direct";
  /**
   * Whether this caller may start a pull by hand ("Sync now"): an instance
   * admin or a manager of the domain. False when the report did not say, so
   * an older server draws no button rather than one it would refuse.
   */
  maySync: boolean;
  /**
   * How the last pull went, the server's own or one started by hand, or null
   * before the first one (or from an older server).
   */
  lastResult: SyncPullResult | null;
  /** When the server pulls the domain next, or null when it has not said. */
  nextDue: string | null;
  /**
   * Until when GitHub's rate limit holds every pull of this instance, or
   * null when no limit holds.
   */
  rateLimitedUntil: string | null;
}

/** How one pull of a team domain went, as the sync route reports it. */
export interface SyncPullResult {
  outcome: "up_to_date" | "applied" | "error";
  /**
   * Why the pull failed, for a caller who may start the next one. Null on a
   * pull that did not fail, and for everybody else.
   */
  error: string | null;
  /** When the pull finished, or null when the report did not say. */
  at: string | null;
}
// The report also carries `owner_identity` in personal mode - the MACHINE
// owner's slot, what a CLI or local stdio share would resolve. It is not read
// here on purpose: a share made from Fluid goes out as the SESSION's identity,
// which `/me/github-identity` answers for, and no screen in this app describes
// the owner's slot. A reader with nothing behind it is a claim to keep true
// for nothing, so the key is ignored until a surface asks for it - at which
// point it is five lines beside `shareIdentity`. The CLI renders it today. The
// server sends it, `agent_identity` and the mode's reason to an admin only, so
// nothing here may depend on them.

/** One kept share branch, as the sync route reports it. */
export interface KeptBranch {
  branch: string;
  message: string;
  reason: string | null;
  /** What kept it (`base`, `head`, `target_gone`, `delete_refused`, `awaited`), or null from an older daemon. */
  kind: string | null;
}

/** The cache key of one domain's sync status. */
export function syncStatusKey(domain: string): readonly unknown[] {
  return ["domains", domain, "sync"];
}

/**
 * The mutation key of a domain's "Sync now", so a surface beside the sync
 * card can tell that the last one failed without owning the mutation.
 */
export function syncPullKey(domain: string): readonly unknown[] {
  return ["domains", domain, "sync", "pull"];
}

/**
 * The cache key of one domain's share plan, and the one key in this app that
 * deliberately sits outside the `["domains", ...]` family.
 *
 * Reading a plan pulls the origin, so this is not a cache of domain content:
 * react-query invalidates by prefix, and a plan filed under `["domains"]`
 * would be refetched - which is to say, would pull - by every bulk domain
 * invalidation in the app. The share dialog's own comment carries the rest of
 * the reasoning, because that is where the invalidation it would collide with
 * is fired from.
 */
export function sharePlanKey(domain: string): readonly unknown[] {
  return ["share-plan", domain];
}

/**
 * One team domain's standing, as the instance-wide summary counts it.
 *
 * Counts and a name, and nothing else. The entry carries its repository, its
 * branch and when it was last checked as well, and none of them is read here on
 * purpose: this is what a share action needs to decide whether to offer itself
 * and what to fill a picker with, while the card that draws a repository reads
 * the per-domain report {@link SyncStatus} is made of.
 */
export interface SyncSummaryEntry {
  domain: string;
  /** Unshared local work, as a count. */
  localChanges: number;
  /**
   * How much of it this session's account last wrote, or null when the report
   * did not say. The pairing a picker row draws, for the reason
   * {@link SyncStatus.ownedChanges} spells out.
   */
  ownedChanges: number | null;
  openProposals: number;
  declinedProposals: number;
  conflicts: number;
  /**
   * The declined layers still carrying open layers above them, by number.
   *
   * The one stack fact a picker must not hide, which is why it rides along
   * with a row that otherwise carries only counts: a wedged chain cannot
   * grow, so a domain offered without it is a domain somebody picks and then
   * finds out about from a refusal. Where the domain sits IN its chain is
   * detail rather than a decision, and stays on the per-domain report.
   */
  stackWedged: number[];
  /** A rebuild left half-done, which the next share or withdraw finishes. */
  repairPending: boolean;
  /** Every layer exists, but they are not grouped on the forge yet. */
  stackLinkPending: boolean;
}

/** Where every team domain on this instance stands, in one read. */
export interface SyncSummary {
  /**
   * Whether this instance has a GitHub credential on file, or null when the
   * report carried no connection block at all. The three states are three
   * different sentences, for the reason {@link SyncStatus.connected} spells
   * out.
   */
  connected: boolean | null;
  /** One entry per team domain; empty on an instance that has none. */
  domains: SyncSummaryEntry[];
}

/**
 * The cache key of the instance-wide sync summary, and the second key in this
 * app that deliberately sits outside the `["domains", ...]` family.
 *
 * Reading the summary probes GitHub for every team domain at once, so it is not
 * a cache of domain content: react-query invalidates by prefix, and a summary
 * filed under `["domains"]` would be refetched - which is to say, would probe -
 * by every bulk domain invalidation in the app, including the ones a share and
 * an import fire on their way out. {@link sharePlanKey} carries the same
 * reasoning for the same reason.
 */
export const SYNC_SUMMARY_KEY = ["sync-summary"] as const;

/**
 * How long a summary stays fresh, in milliseconds.
 *
 * Here rather than at one use site because there are two - the frame's share
 * action and the picker it opens - and a picker that considered the frame's
 * answer stale would probe every origin again in the act of being opened,
 * which is a round trip to GitHub per domain to draw a list already in hand.
 */
export const SYNC_SUMMARY_STALE_MS = 30_000;

/**
 * A count that may arrive as a number or as the list it counts.
 *
 * The engine's status report embeds the proposals and the conflicts themselves
 * while its poll overview counts them, and both spellings reach this surface. A
 * card wants the number either way.
 */
function asCount(value: unknown): number {
  return asNumber(value) ?? asArray(value).length;
}

/**
 * One proposal, whichever list it came from.
 *
 * The number is the identity every write here is addressed by, so a record
 * without one is dropped rather than drawn as a row nothing can be done to.
 */
function readProposal(value: unknown): SyncProposal | null {
  const record = asObject(value);
  const number = asNumber(record?.number);
  if (number === null) {
    return null;
  }
  return {
    number,
    url: asString(record?.url) ?? "",
    title: asString(record?.title) ?? "",
    // The engine spells the three pre-existing statuses PascalCase and the
    // withdrawn one lowercase; fold them here so screens compare one casing.
    status: (asString(record?.status) ?? "open").toLowerCase(),
    reviewState: asString(record?.review_state),
    amendedUpstream: record?.amended_upstream === true,
    feedback: asArray(record?.feedback)
      .map(readFeedback)
      .filter((item): item is ProposalFeedback => item !== null),
    updatedAt: asString(record?.updated_at),
    // Absent on everything shared before the engine recorded it, and null
    // wherever the acting credential had no login: both read as "nobody
    // named", and a row draws nothing rather than a gap.
    authorLogin: asString(record?.author_login),
  };
}

/** One feedback item. A comment with no body is nothing to show. */
function readFeedback(value: unknown): ProposalFeedback | null {
  const record = asObject(value);
  const body = asString(record?.body);
  if (body === null) {
    return null;
  }
  return {
    author: asString(record?.author) ?? "",
    body,
    path: asString(record?.path),
    line: asNumber(record?.line),
    submittedAt: asString(record?.submitted_at),
    kind: asString(record?.kind) ?? "comment",
  };
}

/**
 * One conflict.
 *
 * Both halves or nothing: the id is what the detail and the resolve routes are
 * addressed by, and a path with no id is a conflict nothing on this side can
 * open. The count above it is read from the raw list, so a report that carries
 * bare paths still says how many there are.
 */
function readConflict(value: unknown): SyncConflict | null {
  const record = asObject(value);
  const id = asString(record?.id);
  const path = asString(record?.path);
  if (id === null || path === null) {
    return null;
  }
  return {
    id,
    path,
    kind: asString(record?.kind) ?? "",
    detectedAt: asString(record?.detected_at),
  };
}

/**
 * One row of the per-actor view: a name and a count, or nothing.
 *
 * A row with no name is dropped rather than drawn as an empty cell beside a
 * number, which would read as "somebody" and say nothing.
 */
function readDraftHolder(value: unknown): DraftHolder | null {
  const record = asObject(value);
  const actor = asString(record?.actor);
  return actor === null
    ? null
    : {
        actor,
        ...(asString(record?.actor_display) === null
          ? {}
          : { display: asString(record?.actor_display) }),
        entries: asCount(record?.entries),
      };
}

/** Read a sync status out of the engine's own per-domain report. */
function readSyncStatus(payload: unknown): SyncStatus {
  const record = asObject(payload);
  const connection = asObject(record?.connection);
  const connected = connection?.connected;
  const folderConflicts = asArray(record?.conflicts).filter(
    (entry) => asObject(entry)?.draft !== true,
  );
  return {
    repo: asString(record?.repo) ?? "",
    branch: asString(record?.branch),
    lastChecked: asString(record?.last_checked),
    localChanges: asCount(record?.local_changes),
    // A number or nothing, never a count of a list: this is the one field
    // here that is genuinely absent on an older report, and asNumber keeps
    // "did not say" apart from "none of it is yours".
    ownedChanges: asNumber(record?.owned_changes),
    openProposals: asCount(record?.open_proposals),
    declinedProposals: asCount(record?.declined_proposals),
    // The folder's conflicts only. A reviewing domain's status also lists
    // this session's own draft conflicts (`draft: true`); those are settled
    // from the domain page through the draft routes, so the sync card neither
    // counts them nor opens them, and one conflict is never drawn twice. A
    // number is a count already (the poll overview counts the folder's).
    conflicts: asNumber(record?.conflicts) ?? folderConflicts.length,
    // The key's presence is what says the domain reviews at all: the server
    // leaves both draft keys out of a domain that takes changes directly,
    // where `0 drafts` would read as "you could have some".
    reviewing: record !== null && "my_drafts" in record,
    myDrafts: asNumber(record?.my_drafts),
    // An array or nothing. A caller who may not see who else is drafting is
    // sent no key, and a count the index could not answer arrives as null:
    // neither is an empty list, which would say "nobody else is drafting here".
    drafts: Array.isArray(record?.drafts)
      ? record.drafts
          .map(readDraftHolder)
          .filter((holder): holder is DraftHolder => holder !== null)
      : null,
    behind: typeof record?.behind === "boolean" ? record.behind : null,
    probeError: asString(record?.probe_error),
    mode: asString(record?.mode),
    // Read tolerantly and off the aggregate's own block, which the route lifts
    // onto the per-domain report unchanged. Anything that is not a boolean -
    // an absent block, a block of nonsense, a string "true" - is "no answer"
    // rather than "not connected", because only `false` makes the card speak.
    connected: typeof connected === "boolean" ? connected : null,
    proposals: [
      ...asArray(record?.open_proposals),
      ...asArray(record?.declined_proposals),
    ]
      .map(readProposal)
      .filter((proposal): proposal is SyncProposal => proposal !== null),
    conflictList: folderConflicts
      .map(readConflict)
      .filter((conflict): conflict is SyncConflict => conflict !== null),
    // The four chain keys, which the route always sends and an older report
    // never did: quiet defaults rather than holes, so one reader handles the
    // stacked path and the unstacked one.
    stackNumber: asNumber(record?.stack_number),
    stackWedged: asNumbers(record?.stack_wedged),
    repairPending: record?.repair_pending === true,
    stackLinkPending: record?.stack_link_pending === true,
    keptBranches: asArray(record?.kept_branches)
      .map(readKeptBranch)
      .filter((kept): kept is KeptBranch => kept !== null),
    // Off the connection block, where the route puts it, and tolerant: a mode
    // that is not a word is "this report does not say", which every reader
    // treats as the default mode rather than as personal.
    shareIdentity: asString(connection?.share_identity),
    // Read off the report the way the engine writes it, and anything that is
    // not the one word is the policy every domain had before there were two.
    sharing: asString(record?.sharing) === "direct" ? "direct" : "proposal",
    // Only a literal true draws the button: the route refuses everybody else.
    maySync: record?.may_sync === true,
    lastResult: readPullResult(record?.last_result),
    nextDue: asString(record?.next_due),
    rateLimitedUntil: asString(record?.rate_limited_until),
  };
}

/**
 * The last pull's outcome, or nothing when there is none or it is not one of
 * the three the server words.
 */
function readPullResult(value: unknown): SyncPullResult | null {
  const record = asObject(value);
  const outcome = asString(record?.outcome);
  if (
    outcome !== "up_to_date" &&
    outcome !== "applied" &&
    outcome !== "error"
  ) {
    return null;
  }
  return {
    outcome,
    error: outcome === "error" ? asString(record?.error) : null,
    at: asString(record?.at),
  };
}

/**
 * One kept branch, or nothing when it has no name to key a row by or no
 * sentence to show.
 */
function readKeptBranch(value: unknown): KeptBranch | null {
  const record = asObject(value);
  const branch = asString(record?.branch);
  const message = asString(record?.message);
  if (branch === null || message === null) {
    return null;
  }
  return {
    branch,
    message,
    reason: asString(record?.reason),
    kind: asString(record?.kind),
  };
}

/** Where this team domain stands. 404 for a domain with no origin. */
export async function fetchSyncStatus(domain: string): Promise<SyncStatus> {
  return readSyncStatus(
    await api<unknown>(`/domains/${encodeSegment(domain)}/sync`),
  );
}

/**
 * One summary entry.
 *
 * The name or nothing: it is the handle a share is addressed by, so an entry
 * without one is dropped rather than offered as a row that would open a dialog
 * pointing at no domain.
 */
function readSummaryEntry(value: unknown): SyncSummaryEntry | null {
  const record = asObject(value);
  const domain = asString(record?.domain);
  if (domain === null) {
    return null;
  }
  return {
    domain,
    localChanges: asCount(record?.local_changes),
    ownedChanges: asNumber(record?.owned_changes),
    openProposals: asCount(record?.open_proposals),
    declinedProposals: asCount(record?.declined_proposals),
    conflicts: asCount(record?.conflicts),
    stackWedged: asNumbers(record?.stack_wedged),
    repairPending: record?.repair_pending === true,
    stackLinkPending: record?.stack_link_pending === true,
  };
}

/**
 * Where every team domain stands, in counts. Admin only.
 *
 * An instance with GitHub switched off refuses this with a 409, and an instance
 * with no credential on file is reported rather than refused - `connected` is
 * false and the entries are local state alone.
 */
export async function fetchSyncSummary(): Promise<SyncSummary> {
  const record = asObject(await api<unknown>("/sync"));
  const connected = asObject(record?.connection)?.connected;
  return {
    // Only a literal boolean is an answer, the way the per-domain report reads
    // the same block: anything else is "this report does not say".
    connected: typeof connected === "boolean" ? connected : null,
    domains: asArray(record?.domains)
      .map(readSummaryEntry)
      .filter((entry): entry is SyncSummaryEntry => entry !== null),
  };
}

/** Pull this team domain's origin now. */
export async function syncDomain(domain: string): Promise<unknown> {
  return api<unknown>(`/domains/${encodeSegment(domain)}/sync`, {
    method: "POST",
  });
}

/**
 * One file a share would carry, as the plan reports it.
 *
 * `lastAuthor` is the OKF actor the file's own frontmatter records as having
 * written it - `human:ada` for a person, an agent's own name for an agent -
 * and null wherever there is nothing to read: a deleted file, a file edited
 * outside the engine, an older server that names nobody. It is last-writer
 * provenance rather than authorship, and it is what lets the share dialog
 * open with a person's own work already ticked.
 */
export interface ShareChange {
  path: string;
  kind: string;
  lastAuthor: string | null;
  /**
   * The SHA-256 of the file's current content, the digest a discard is
   * guarded by; null for a deletion and on an older server.
   */
  sha: string | null;
}

/** What a share would do, before anybody commits to doing it. */
export interface SharePlan {
  /**
   * `create`, `update`, `stack`, `amend`, `nothing_to_share`,
   * `conflicts_pending`, `proposal_diverged`, or, on a domain that shares
   * directly, `commit` and `proposal_open` - the server's own word for what
   * the button would do, which is also what decides whether there is a button
   * at all.
   */
  action: string;
  /** The title the proposal would carry, the server's own if none was given. */
  effectiveTitle: string;
  changes: ShareChange[];
  /** The proposal an `update` would go into; null for the other actions. */
  number: number | null;
  url: string | null;
  /**
   * How many conflicts are waiting, on a `conflicts_pending` plan; null on
   * every other action, and on a report that named none.
   *
   * The one number that turns "settle the conflicts first" into something a
   * reader can size the work from before opening the screen that settles them.
   */
  count: number | null;
  /**
   * The open layer a `stack` would sit on, and its title; null on every other
   * action. The whole difference between stacking and opening a lone proposal
   * is what it lands on, so the plan names it.
   */
  topNumber: number | null;
  topTitle: string | null;
  /**
   * How many layers an `amend` would rebuild; null on every other action.
   *
   * The difference between amending the top layer and amending one under it:
   * the second re-bases work that is already in front of reviewers.
   */
  layersAbove: number | null;
  /**
   * How the domain shares, from its MANIFEST: `direct` commits straight to
   * the branch, `proposal` opens one for review. Anything else - an older
   * server - reads as `proposal`, today's behaviour.
   */
  sharing: "proposal" | "direct";
  /** The branch a `commit` plan would commit onto; null on every other action. */
  branch: string | null;
  /**
   * The title of the proposal an `amend` would land on, or of the one that
   * blocks a `proposal_open` plan; null elsewhere.
   */
  title: string | null;
  /**
   * On a `proposal_open` plan: whether the proposal in the way is the
   * caller's own (merge or withdraw it) or another person's (share again
   * once it is merged or closed). True when the server names nobody, as an
   * older server's `proposal_open` was always the caller's own.
   */
  own: boolean;
  /**
   * On a `proposal_open` plan of a domain that reviews changes: the server's
   * sentence that says whose proposal is open and what to do, shown as given.
   * Absent elsewhere, and from an older server.
   */
  guidance?: string | null;
  /**
   * How a direct domain's share will go when it is not the plain commit:
   * the server's own sentences, shown as given, for example that it opens a
   * proposal if the branch refuses it again. Null otherwise, and from an
   * older server.
   */
  note: string | null;
  /**
   * The server's sentence when a change of letter case in this share will not
   * reach the team; null otherwise, and from an older server.
   */
  spellingNote: string | null;
  /**
   * The team marker this share adds to the MANIFEST, with the server's
   * reason, when it adds one; null otherwise, and from an older server. It
   * is not in `changes`: the folder does not hold it yet, and `changes` is
   * what a person ticks and discards.
   */
  teamMarker: TeamMarker | null;
  /**
   * This session's own drafts that do not fit the team's text, in a domain
   * that reviews changes: the plan's `draft_conflicts` (a plan of every file)
   * or its `conflicts` (a `conflicts_pending` plan of named files). Empty
   * elsewhere, and from an older server. A file among them cannot travel
   * until it is settled.
   */
  draftConflicts: DraftConflict[];
}

/** A file a share adds on its own, and why: the team marker in the MANIFEST. */
export interface TeamMarker {
  path: string;
  reason: string;
}

/** Read a `team_marker` entry off a plan or a share receipt. */
export function readTeamMarker(payload: unknown): TeamMarker | null {
  const record = asObject(payload);
  const path = asString(record?.path);
  const reason = asString(record?.reason);
  return path === null || reason === null ? null : { path, reason };
}

/**
 * Where a shared proposal sits in its chain, as the share outcome reports it.
 *
 * Two fields with one rule between them, which is why they are read together
 * rather than field by field at a use site: `stackPosition` is `[layer, open
 * layers]` with a 1-based layer and is the gate on whether there is a chain at
 * all, while `stackNumber` is named only when there is one. On the stacked
 * path the position is always set and the number is null until the call that
 * groups the chain on the forge lands, so a renderer that keyed off the number
 * would print "stack #null" over a chain that is perfectly real.
 */
export interface StackPlacement {
  stackNumber: number | null;
  /** `[layer, open layers]`, 1-based, or null off the stacked path. */
  stackPosition: [number, number] | null;
}

/** Read a placement off whatever the share outcome carried. */
export function readStackPlacement(payload: unknown): StackPlacement {
  const record = asObject(payload);
  const position = asArray(record?.stack_position);
  const layer = asNumber(position[0]);
  const open = asNumber(position[1]);
  return {
    stackNumber: asNumber(record?.stack_number),
    // Both halves or nothing: half a position says neither which layer this
    // is nor how many there are, and either alone is unprintable.
    stackPosition: layer === null || open === null ? null : [layer, open],
  };
}

/**
 * What sharing would do right now.
 *
 * A read that writes the working tree: the route pulls the origin first so the
 * plan is about the team's current state rather than about a stale copy, which
 * is why a read-only instance refuses it.
 */
export async function fetchShareChanges(domain: string): Promise<SharePlan> {
  const record = asObject(
    await api<unknown>(`/domains/${encodeSegment(domain)}/sync/changes`),
  );
  return {
    action: asString(record?.action) ?? "create",
    effectiveTitle: asString(record?.effective_title) ?? "",
    changes: asArray(record?.changes)
      .map((entry) => {
        const change = asObject(entry);
        const path = asString(change?.path);
        return path === null
          ? null
          : {
              path,
              kind: asString(change?.kind) ?? "",
              // A server that names nobody reads exactly like a file nobody
              // is named for, which is the same thing to every reader of it.
              lastAuthor: asString(change?.last_author),
              sha: asString(change?.sha),
            };
      })
      .filter((change): change is ShareChange => change !== null),
    number: asNumber(record?.number),
    url: asString(record?.url),
    count: asNumber(record?.count),
    topNumber: asNumber(record?.top_number),
    topTitle: asString(record?.top_title),
    layersAbove: asNumber(record?.layers_above),
    // The same tolerant read the status makes of the same word: a plan from a
    // server that predates the policy is a proposal plan, which is what it
    // has always been.
    sharing: asString(record?.sharing) === "direct" ? "direct" : "proposal",
    branch: asString(record?.branch),
    title: asString(record?.title),
    own: record?.own !== false,
    guidance: asString(record?.guidance),
    note: asString(record?.note),
    spellingNote: asString(record?.spelling_note),
    teamMarker: readTeamMarker(record?.team_marker),
    // A plan of every file names them beside its action; a plan of named
    // files that one of them blocks names them as its `conflicts`.
    draftConflicts: readDraftConflicts(
      asArray(record?.draft_conflicts ?? record?.conflicts).filter(
        (entry) => asObject(entry)?.draft === true,
      ),
    ),
  };
}

/**
 * Share this domain's local changes as a proposal, as a new layer on the chain
 * already open, or into an open layer named by number.
 *
 * The outcome comes back as the engine's own report rather than as a shape read
 * here: it is five different answers (`proposed`, `updated`,
 * `nothing_to_share`, `conflicts_pending`, `proposal_diverged`) and the screen
 * that asked is the one that knows which of them it is looking for.
 * {@link readStackPlacement} is how the two that landed say where in the chain
 * they landed. On a direct domain a `branch_protected` answer can offer the
 * same share as a proposal (`fallback: "proposal"`), and a `proposed` one can
 * say it fell back to a proposal after the branch refused the commit.
 */
export async function shareDomain(
  domain: string,
  body: {
    title?: string;
    description?: string;
    proposal?: number;
    /**
     * The files to carry, when they are some of them rather than all of them.
     * Left out entirely for a share of everything, so the common case is the
     * request it always was.
     */
    files?: string[];
    /**
     * On a domain that shares directly: `true` shares as a proposal, `false`
     * tries the direct commit only. Left out, the engine decides.
     */
    as_proposal?: boolean;
  },
): Promise<unknown> {
  return api<unknown>(`/domains/${encodeSegment(domain)}/sync/share`, {
    method: "POST",
    body: JSON.stringify(body),
  });
}

/**
 * One share of one domain as the server follows it: a job that runs, ends with
 * the share's answer, or fails with a sentence.
 *
 * `POST .../sync/share` answers 202 with this view when the share outlives the
 * wait, and `GET` on the same path reads it again. Read here rather than
 * typed off the wire, because a body that is neither a job nor an outcome
 * must not pass for either.
 */
export type ShareJob = {
  /** The job's id. */
  id: string;
  /** The id of the request that started it, when the server names it. */
  requestId: string | null;
} & (
  | {
      state: "running";
      step: string;
      filesTotal: number;
      filesSent: number;
    }
  | { state: "done"; result: unknown }
  | {
      state: "failed";
      message: string;
      step: string;
      filesSent: number;
      /** Null from a server that does not send it. */
      filesTotal: number | null;
    }
);

/**
 * Read a body as a share job, or null when it is not one. A share's own
 * outcome has no `state` and no job `id`, which is what tells the two apart.
 */
export function readShareJob(body: unknown): ShareJob | null {
  const record = asObject(body);
  const id = record === null ? null : asString(record.id);
  if (record === null || id === null) {
    return null;
  }
  const requestId = asString(record.request_id);
  switch (record.state) {
    case "running":
      return {
        id,
        requestId,
        state: "running",
        step: asString(record.step) ?? "",
        filesTotal: asNumber(record.files_total) ?? 0,
        filesSent: asNumber(record.files_sent) ?? 0,
      };
    case "done":
      return { id, requestId, state: "done", result: record.result };
    case "failed":
      return {
        id,
        requestId,
        state: "failed",
        message: asString(record.message) ?? "The share failed.",
        step: asString(record.step) ?? "",
        filesSent: asNumber(record.files_sent) ?? 0,
        filesTotal: asNumber(record.files_total),
      };
    default:
      return null;
  }
}

/** The cache key of one domain's share job. */
export function shareJobKey(domain: string): readonly unknown[] {
  return ["share-job", domain];
}

/**
 * The last share of this domain since the server started, or null when none
 * ran (the server answers 404) or the answer is not a job.
 */
export async function fetchShareJob(domain: string): Promise<ShareJob | null> {
  try {
    return readShareJob(
      await api<unknown>(`/domains/${encodeSegment(domain)}/sync/share`),
    );
  } catch (error) {
    if (error instanceof ApiProblem && error.status === 404) {
      return null;
    }
    throw error;
  }
}

/**
 * What a withdraw did, on the forge and on this copy.
 *
 * The three file lists are the reason this is read rather than passed through
 * as the engine's own JSON: a revert rewrites the working tree and re-indexes
 * the domain, so a caller has to be able to tell a withdraw that only closed a
 * pull request from one that moved files under every list on the screen.
 */
export interface WithdrawReceipt {
  number: number;
  /** Whether a live pull request was closed, as opposed to only a record. */
  closed: boolean;
  /** What the record now says, which is `withdrawn`. */
  status: string;
  /** Files a revert put back from the origin, and files it removed. */
  restored: string[];
  deleted: string[];
  /** Files a reviewer amended on the branch, which a revert leaves alone. */
  skippedDiverged: string[];
  /**
   * Files whose pre-share content is nowhere to be had, so no revert could put
   * them back. A different reason from {@link WithdrawReceipt.skippedDiverged}
   * and worth its own sentence: nobody moved on from these, they simply cannot
   * be restored, and somebody has to know which ones.
   */
  skippedReverts: string[];
  /** Whether the chain around the withdrawn layer was rebuilt. */
  repaired: boolean;
  /**
   * The NEW stack number that rebuild allocated, or null.
   *
   * Null covers both "no repair happened" and "the survivors no longer make a
   * chain", so it is read together with {@link WithdrawReceipt.repaired}
   * rather than alone. Stack numbers come off the same sequence as proposal
   * numbers, so the old one never comes back.
   */
  restacked: number | null;
}

/** Close a proposal on the forge; `revert` also restores the shared files. */
export async function withdrawProposal(
  domain: string,
  number: number,
  revert: boolean,
): Promise<WithdrawReceipt> {
  const record = asObject(
    await api<unknown>(
      `/domains/${encodeSegment(domain)}/sync/proposals/${number}/withdraw`,
      { method: "POST", body: JSON.stringify({ revert }) },
    ),
  );
  return {
    // The number that was asked for, when the answer did not repeat it.
    number: asNumber(record?.number) ?? number,
    closed: record?.closed === true,
    status: asString(record?.status) ?? "withdrawn",
    restored: asStrings(record?.restored),
    deleted: asStrings(record?.deleted),
    skippedDiverged: asStrings(record?.skipped_diverged),
    skippedReverts: asStrings(record?.skipped_reverts),
    repaired: record?.repaired === true,
    restacked: asNumber(record?.restacked),
  };
}

/** One conflict with every side of it, for the screen that settles it. */
export interface ConflictDetail {
  id: string;
  path: string;
  kind: string;
  /** The shared start, the local side and the team's, each null when the
   * stored side is not UTF-8 - `note` says so when one is. */
  base: string | null;
  local: string | null;
  upstream: string | null;
  note: string | null;
}

/** Both sides of one conflict, by id. */
export async function fetchConflict(
  domain: string,
  id: string,
): Promise<ConflictDetail> {
  const record = asObject(
    await api<unknown>(
      `/domains/${encodeSegment(domain)}/sync/conflicts/${encodeSegment(id)}`,
    ),
  );
  return {
    // The id that was asked for, when the answer did not repeat it: this is
    // the handle the resolve below is addressed by, and losing it would leave
    // a detail nothing can be done to.
    id: asString(record?.id) ?? id,
    path: asString(record?.path) ?? "",
    kind: asString(record?.kind) ?? "",
    base: asString(record?.base),
    local: asString(record?.local),
    upstream: asString(record?.upstream),
    note: asString(record?.note),
  };
}

/**
 * Settle one conflict of the folder by id: `mine`, `theirs`, or `merged` with
 * content. For a file beside the pages, taking the team's keeps a copy of the
 * folder's, and the receipt says so.
 */
export async function resolveConflict(
  domain: string,
  id: string,
  resolution: string,
  content?: string,
): Promise<DraftResolveReceipt> {
  return resolveReceipt(
    await api<unknown>(
      `/domains/${encodeSegment(domain)}/sync/conflicts/${encodeSegment(id)}/resolve`,
      { method: "POST", body: JSON.stringify({ resolution, content }) },
    ),
    resolution,
  );
}

/**
 * Why one of your drafts does not fit the team's text, in the server's word:
 * `EditEdit`, `EditDelete`, `DeleteEdit`, `AddAdd`, `UnknownStart` or
 * `AddressTaken`. Kept as a string, so a word this side has not been taught
 * still opens the dialog rather than vanishing.
 */
export type DraftConflictKind = string;

/** One of this session's own drafts that does not fit the team's text. */
export interface DraftConflict {
  /** `d` and seven hex digits; what the draft routes are addressed by. */
  id: string;
  /** The draft's path, or the deletion's when it stands alone. */
  path: string;
  kind: DraftConflictKind;
  /** The path a moved draft left, or null. */
  movedFrom: string | null;
  /** For `AddressTaken`: the team's path that holds the address, or null. */
  other: string | null;
  /**
   * For `AddressTaken`: the page's own conflict when the team also changed or
   * deleted the page, or null. A new address does not settle that one.
   */
  pageKind: DraftConflictKind | null;
  /** A file beside the pages rather than a page. */
  file: boolean;
}

/** This session's own draft conflicts in one domain, and its merged drafts. */
export interface DraftConflicts {
  conflicts: DraftConflict[];
  /** Paths of drafts a merge changed since they last settled, sorted. */
  merged: string[];
  /**
   * What cannot be done with these conflicts here, in the server's own
   * sentence: none can be settled on a read-only server or without write
   * access, only the team's text can be taken on a locked domain or an
   * archived repository. Null when every choice is open.
   */
  settleNote: string | null;
}

/** One draft conflict with its sides, for the dialog that settles it. */
export interface DraftConflictDetail extends DraftConflict {
  base: string | null;
  local: string | null;
  upstream: string | null;
  /**
   * What the team's side is (the SHA-256 of its bytes, `absent` or
   * `unreadable`), handed back with a resolve so a team change made since it
   * was shown is refused rather than overwritten. Null from an older server.
   */
  upstreamSha256: string | null;
  /** With a `pageKind`: the team's text of her own page, null when deleted. */
  pageUpstream: string | null;
  /**
   * A draft from before 0.32.0, whose copy Take theirs keeps first. Null from
   * an older server, which does not say.
   */
  oldDraft: boolean | null;
  /** For her deletion of a page or file the team moved: where it went. */
  movedTo: string | null;
  note: string | null;
}

/** What settling one conflict did, a draft's or the folder's. */
export interface DraftResolveReceipt {
  /** `mine`, `theirs` or `merged`. */
  kept: string;
  /** Whether a copy of the text or file was kept before taking the team's. */
  keptCopy: boolean;
  /** For a kept file: where to find it, in the server's words. */
  keptNote: string | null;
  /** The draft landed but its copy on the server's disk did not. */
  draftWarning: string | null;
  /** How many conflicts are left, or null when they could not be counted. */
  remaining: number | null;
}

/**
 * The cache key of one domain's own draft conflicts.
 *
 * Under the `["domains", ...]` family on purpose: the list is a plain GET that
 * pulls nothing, so a bulk invalidation re-reading it costs one round trip,
 * and a Sync now that merged a team change into a draft is then shown at once.
 */
export function draftConflictsKey(domain: string): readonly unknown[] {
  return ["domains", domain, "draft-conflicts"];
}

/** The cache key of one draft conflict with its sides. */
export function draftConflictKey(
  domain: string,
  id: string,
): readonly unknown[] {
  return ["domains", domain, "draft-conflicts", id];
}

/** One draft conflict entry, or nothing when it has no id or path. */
export function readDraftConflict(value: unknown): DraftConflict | null {
  const record = asObject(value);
  const id = asString(record?.id);
  const path = asString(record?.path);
  if (id === null || path === null) {
    return null;
  }
  return {
    id,
    path,
    kind: asString(record?.kind) ?? "",
    movedFrom: asString(record?.moved_from),
    other: asString(record?.other),
    pageKind: asString(record?.page_kind),
    file: record?.file === true,
  };
}

/** Every entry of a list that reads as a draft conflict. */
function readDraftConflicts(value: unknown): DraftConflict[] {
  return asArray(value)
    .map(readDraftConflict)
    .filter((conflict): conflict is DraftConflict => conflict !== null);
}

function draftConflictsPath(domain: string, id?: string): string {
  const base = `/domains/${encodeSegment(domain)}/drafts/conflicts`;
  return id === undefined ? base : `${base}/${encodeSegment(id)}`;
}

/**
 * This session's own draft conflicts and merged drafts in `domain`.
 *
 * Any writer may ask, the editor with no share role included: the route is
 * the draft's author's, where `/sync` is the folder's and needs that role. A
 * list that cannot be read is refused with the server's sentence (422), never
 * answered as empty.
 */
export async function fetchDraftConflicts(
  domain: string,
): Promise<DraftConflicts> {
  const record = asObject(await api<unknown>(draftConflictsPath(domain)));
  return {
    conflicts: readDraftConflicts(record?.conflicts),
    merged: asStrings(record?.merged),
    settleNote: asString(record?.settle_note),
  };
}

/** One of this session's draft conflicts, with its sides. */
export async function fetchDraftConflict(
  domain: string,
  id: string,
): Promise<DraftConflictDetail> {
  const record = asObject(await api<unknown>(draftConflictsPath(domain, id)));
  return {
    // The id that was asked for, when the answer did not repeat it: the
    // resolve is addressed by it.
    ...(readDraftConflict({ id, ...record }) ?? {
      id,
      path: "",
      kind: "",
      movedFrom: null,
      other: null,
      pageKind: null,
      file: false,
    }),
    base: asString(record?.base),
    local: asString(record?.local),
    upstream: asString(record?.upstream),
    upstreamSha256: asString(record?.upstream_sha256),
    pageUpstream: asString(record?.page_upstream),
    oldDraft: typeof record?.old_draft === "boolean" ? record.old_draft : null,
    movedTo: asString(record?.moved_to),
    note: asString(record?.note),
  };
}

/**
 * Settle one draft conflict: `mine`, `theirs`, or `merged` with content.
 *
 * `expectedUpstream` is the `upstreamSha256` of the sides that were shown:
 * the server refuses the resolve (409) when the team's side changed since,
 * so nobody settles against team text they did not see.
 */
export async function resolveDraftConflict(
  domain: string,
  id: string,
  resolution: string,
  content?: string,
  expectedUpstream?: string | null,
): Promise<DraftResolveReceipt> {
  return resolveReceipt(
    await api<unknown>(`${draftConflictsPath(domain, id)}/resolve`, {
      method: "POST",
      body: JSON.stringify({
        resolution,
        content,
        ...(expectedUpstream == null
          ? {}
          : { expected_upstream_sha256: expectedUpstream }),
      }),
    }),
    resolution,
  );
}

/** What a resolve answered, as a receipt; `resolution` is what was asked. */
function resolveReceipt(raw: unknown, resolution: string): DraftResolveReceipt {
  const record = asObject(raw);
  return {
    kept: asString(record?.kept) ?? resolution,
    keptCopy: record?.kept_copy === true,
    keptNote: asString(record?.kept_note),
    draftWarning: asString(record?.draft_warning),
    remaining: asNumber(record?.remaining),
  };
}

/** The engram a changed file holds, when it holds one and it parses. */
export interface LocalChangeEngram {
  permalink: string;
  title: string;
}

/**
 * One unshared change, as the offline list reports it: the path, what
 * happened to it, the digest of its current content (null for a deletion),
 * both sizes (null where a side is absent), whether either side is binary,
 * and the engram behind it.
 */
export interface LocalChange {
  path: string;
  kind: string;
  sha: string | null;
  sizeBefore: number | null;
  sizeAfter: number | null;
  binary: boolean;
  engram: LocalChangeEngram | null;
}

/** Every unshared change of one domain, and the files too large to share. */
export interface LocalChangeList {
  domain: string;
  /** `team` or `review`: what the changes are measured against. */
  mode: string;
  changes: LocalChange[];
  skippedLarge: { path: string; size: number }[];
}

/** One change with both sides, as the detail route answers. */
export interface ChangeDetail extends LocalChange {
  /** The team's copy; null for an addition, a binary file or a withheld side. */
  base: string | null;
  /** This copy; null for a deletion, a binary file or a withheld side. */
  current: string | null;
  /** A text side above the server's cap was withheld; the sizes still say how big. */
  tooLarge: boolean;
}

/** One path a discard left as it stands, and why. */
export interface DiscardRefusal {
  path: string;
  reason: string;
  detail?: string;
  proposal?: number;
}

/** What a discard did, path by path. */
export interface DiscardReceipt {
  restored: string[];
  deleted: string[];
  cleared: { path: string; kind: string }[];
  /**
   * Each refused path, with its reason and, for `no_base_copy`, why; for
   * `share_pending`, the proposal whose share did not finish.
   */
  refused: DiscardRefusal[];
  reindexed: number;
}

/**
 * The cache key of one domain's offline change list. Under the domain's own
 * prefix: a read with no side effect.
 */
export function localChangesKey(domain: string): readonly unknown[] {
  return ["domains", domain, "changes"];
}

/** The cache key of one change's two sides, for the same reason. */
export function localChangeKey(
  domain: string,
  path: string,
): readonly unknown[] {
  return ["domains", domain, "change", path];
}

/** One change off the list, or null for an entry with no path to address it by. */
export function readLocalChange(value: unknown): LocalChange | null {
  const record = asObject(value);
  const path = asString(record?.path);
  if (path === null) {
    return null;
  }
  const engram = asObject(record?.engram);
  const permalink = asString(engram?.permalink);
  return {
    path,
    kind: asString(record?.kind) ?? "",
    sha: asString(record?.sha),
    sizeBefore: asNumber(record?.size_before),
    sizeAfter: asNumber(record?.size_after),
    binary: record?.binary === true,
    engram:
      permalink === null
        ? null
        : { permalink, title: asString(engram?.title) ?? permalink },
  };
}

/** Every unshared change of a team domain, offline: never pulls, served read-only. */
export async function fetchLocalChanges(
  domain: string,
): Promise<LocalChangeList> {
  const record = asObject(
    await api<unknown>(`/domains/${encodeSegment(domain)}/changes`),
  );
  return {
    domain: asString(record?.domain) ?? domain,
    mode: asString(record?.mode) ?? "team",
    changes: asArray(record?.changes)
      .map(readLocalChange)
      .filter((change): change is LocalChange => change !== null),
    skippedLarge: asArray(record?.skipped_large)
      .map((entry) => {
        const item = asObject(entry);
        const path = asString(item?.path);
        return path === null ? null : { path, size: asNumber(item?.size) ?? 0 };
      })
      .filter(
        (entry): entry is { path: string; size: number } => entry !== null,
      ),
  };
}

/** Both sides of one change. The path is encoded per segment, the way an engram's permalink is. */
export async function fetchChange(
  domain: string,
  path: string,
): Promise<ChangeDetail> {
  const payload = await api<unknown>(
    `/domains/${encodeSegment(domain)}/changes/${encodePermalink(path)}`,
  );
  const record = asObject(payload);
  // The path that was asked for, when the answer did not repeat it: it is the
  // handle a discard is addressed by, and a detail that lost it is a pane
  // nothing can be done about.
  const change = readLocalChange(payload) ?? {
    path,
    kind: asString(record?.kind) ?? "",
    sha: null,
    sizeBefore: null,
    sizeAfter: null,
    binary: false,
    engram: null,
  };
  return {
    ...change,
    base: asString(record?.base),
    current: asString(record?.current),
    tooLarge: record?.too_large === true,
  };
}

/** A discard receipt, tolerant of an answer that carries none of it. */
export function readDiscardReceipt(value: unknown): DiscardReceipt {
  const record = asObject(value);
  const pathsOf = (key: string) => asStrings(record?.[key]);
  return {
    restored: pathsOf("restored"),
    deleted: pathsOf("deleted"),
    cleared: asArray(record?.cleared)
      .map((entry) => {
        const item = asObject(entry);
        const path = asString(item?.path);
        return path === null
          ? null
          : { path, kind: asString(item?.kind) ?? "" };
      })
      .filter(
        (entry): entry is { path: string; kind: string } => entry !== null,
      ),
    refused: asArray(record?.refused)
      .map((entry) => {
        const item = asObject(entry);
        const path = asString(item?.path);
        if (path === null) return null;
        const refusal: DiscardRefusal = {
          path,
          reason: asString(item?.reason) ?? "",
        };
        const detail = asString(item?.detail);
        if (detail !== null) refusal.detail = detail;
        const proposal = asNumber(item?.proposal);
        if (proposal !== null) refusal.proposal = proposal;
        return refusal;
      })
      .filter((entry): entry is DiscardRefusal => entry !== null),
    reindexed: asNumber(record?.reindexed) ?? 0,
  };
}

/** Put chosen paths back the way the team has them, guarded by the digests the caller looked at. */
export async function discardChanges(
  domain: string,
  targets: { path: string; sha: string | null }[],
): Promise<DiscardReceipt> {
  return readDiscardReceipt(
    await api<unknown>(`/domains/${encodeSegment(domain)}/changes/discard`, {
      method: "POST",
      body: JSON.stringify({ paths: targets }),
    }),
  );
}

/**
 * The sentence a refused path wears, per reason, in the server's own terms.
 * `detail` says why a `no_base_copy` happened; `proposal` names the proposal
 * of a `share_pending`.
 */
export function refusalSentence(
  reason: string,
  detail?: string,
  proposal?: number,
): string {
  switch (reason) {
    case "changed_since":
      return "Changed since you looked.";
    case "not_a_change":
      return "Already matches the team's copy.";
    case "no_base_copy":
      switch (detail) {
        case "no_blob_recorded":
          return "This proposal was shared by an older version and keeps no copy of this file. Withdraw the proposal to undo it.";
        case "digest_mismatch":
          return "The proposal's copy of this file on GitHub does not match what was shared. Nothing was changed.";
        case undefined:
          return "The team's copy of this file is missing on this machine, so it cannot be put back.";
        case "not_fetched":
          return "The proposal's copy of this file is not on this machine, and there is no GitHub connection to fetch it. Connect GitHub, then try again.";
        case "fetch_failed":
          return "The proposal's copy of this file is not on this machine and could not be fetched from GitHub. Try again when you are online.";
        default:
          return "The content this file goes back to is not at hand, so it cannot be put back.";
      }
    case "share_pending":
      return proposal === undefined
        ? "The last share into this file's proposal did not finish. Share into it again, then discard this file."
        : `The last share into proposal #${proposal} did not finish. Share into it again, then discard this file.`;
    case "unknown_path":
      return "Not among this domain's unshared changes.";
    case "open_in_editor":
      return "Close the editor first.";
    default:
      return `Refused: ${reason}.`;
  }
}

/** One verify finding raised over an archived entry's markdown. */
export interface ArchiveFinding {
  rule: string;
  severity: string;
  message: string;
  line: number | null;
}

/** One entry of an uploaded archive, and what became of it. */
export interface ArchiveEntry {
  /** The entry's path inside the archive, domain-relative. */
  path: string;
  /** preview: new | collides | invalid | ignored. import: created | overwritten | skipped | invalid | ignored. */
  status: string;
  permalink: string | null;
  /** Why the entry was not written, in the words of whatever refused it. */
  reason: string | null;
  findings: ArchiveFinding[];
}

/** The per-entry report of a preview or an import, with its counters. */
export interface ArchiveReport {
  entries: ArchiveEntry[];
  /**
   * Preview only: entries that would be created. Renamed off the wire's `new`,
   * which reads as the operator rather than as a count at every use site.
   */
  newEntries: number;
  /** Preview only: entries whose path or permalink is already taken. */
  collides: number;
  written: number;
  skipped: number;
  invalid: number;
  ignored: number;
  /** How many distinct linked files were taken in as attachments. */
  filesLinked: number;
  /** Every link to a local file that was not taken, with its reason. */
  notTaken: ArchiveNotTaken[];
}

/** One link a note makes to a file the import did not take in. */
export interface ArchiveNotTaken {
  /** The path of the note that links the file. */
  note: string;
  /** The link target as the note names it. */
  target: string;
  /** missing | outside | not_allowed | too_large | bad_name. */
  reason: string;
}

/**
 * Where a domain's archive is downloaded from.
 *
 * An address rather than a fetch: the download is a cookie-authenticated GET
 * that an anchor performs, so the browser saves the file itself instead of the
 * app holding a whole archive in memory to hand back to it.
 */
export function archiveDownloadUrl(domain: string): string {
  return `${API_BASE}/domains/${encodeSegment(domain)}/archive`;
}

/** The counters and entries a screen shows, out of the generated shape. */
function readArchiveReport(report: ArchiveReportWire): ArchiveReport {
  return {
    entries: report.entries.map((entry) => ({
      path: entry.path,
      status: entry.status,
      permalink: entry.permalink ?? null,
      reason: entry.reason ?? null,
      findings: entry.findings.map((finding) => ({
        rule: finding.rule,
        severity: finding.severity,
        message: finding.message,
        line: finding.line ?? null,
      })),
    })),
    // A preview tallies these two and an import tallies the four below, so
    // each pair arrives at zero in the other's report. Read tolerantly all the
    // same: a counter a report does not carry is none of them, not a hole a
    // counter line would print as `undefined`.
    newEntries: asCount(report.new),
    collides: asCount(report.collides),
    written: report.written,
    skipped: report.skipped,
    invalid: report.invalid,
    ignored: report.ignored,
    // A server from before linked files were taken carries neither field.
    filesLinked: asCount(report.files_linked),
    notTaken: (report.not_taken ?? []).map((item) => ({
      note: item.note,
      target: item.target,
      reason: item.reason,
    })),
  };
}

/** Dry-run an archive upload: what each entry would become. Writes nothing. */
export async function previewArchive(
  domain: string,
  data: ArrayBuffer,
): Promise<ArchiveReport> {
  return readArchiveReport(
    await api<ArchiveReportWire>(
      `/domains/${encodeSegment(domain)}/archive/preview`,
      { method: "POST", body: data, headers: ZIP_HEADERS },
    ),
  );
}

/** Import an archive, running the verb the preview dry-ran. */
export async function importArchive(
  domain: string,
  data: ArrayBuffer,
  policy: "skip" | "overwrite",
): Promise<ArchiveReport> {
  // `skip` is the server's own default, so it is left unsaid: the query
  // parameter appears exactly when somebody chose the other thing.
  const query = policy === "overwrite" ? "?policy=overwrite" : "";
  return readArchiveReport(
    await api<ArchiveReportWire>(
      `/domains/${encodeSegment(domain)}/archive/import${query}`,
      { method: "POST", body: data, headers: ZIP_HEADERS },
    ),
  );
}
