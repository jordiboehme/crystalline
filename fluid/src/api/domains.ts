/**
 * The domain listing, read defensively.
 *
 * `GET /domains` passes the engine's own JSON through untouched, which is the
 * point (the MCP tools and this API answer with one payload rather than two
 * shapes that drift) and also means the OpenAPI document types it as an opaque
 * object. So the shape is asserted here, once, by reading it rather than by
 * casting it: a field that is missing or a different type is dropped instead of
 * turning into a `TypeError` three components deep.
 */

import { api } from "./client";
import { asObject, asStrings } from "./json";

/** One registered domain, as much of it as a client can rely on. */
export interface DomainSummary {
  /** The domain name, which is its key everywhere else. */
  name: string;
  /** `file` for a folder of markdown, `virtual` for a database-backed domain. */
  kind: string | null;
  /**
   * How many engrams it holds, or null when the listing did not say. The
   * MANIFEST is the domain's page and not one of them, so it is taken off here,
   * once for every place that shows the number. A listing that does not say
   * whether there is a MANIFEST (an older server) keeps its own number.
   */
  engrams: number | null;
  /**
   * When this domain was last synced into the index, or null when the listing
   * did not say. A sync is not the same fact as an engram being recorded, so
   * whatever shows it has to name it as what it is.
   */
  lastSync: string | null;
  /** The routing bullets from its MANIFEST: what this domain is for. */
  whenToUse: string[];
  /**
   * Whether the domain is private: visible only to its owner, the accounts
   * invited into it and instance admins.
   *
   * False for a shared domain and false for a listing that does not say -
   * an older server, or an installation with no accounts database, where no
   * domain has ever been made private. A domain this session may not read is
   * not in the listing at all, so a row is never withheld here, only marked.
   */
  private: boolean;
  /**
   * `"overlay"` while this domain reviews changes before they land - every
   * write joins its author's own draft and the folder changes only through a
   * reviewed proposal - and null while it takes changes directly, which is how
   * a domain starts out and what an older server says about every domain.
   */
  review: string | null;
  /**
   * How many drafts this session's own account holds in this domain, null when
   * the domain takes changes directly (nobody can draft there), and null again
   * when the server could not count them.
   *
   * It rides on the listing rather than only on the domain's sync status
   * because that status is gated with the share verbs: a plain member of a
   * reviewing domain could not reach their own count, and a count of your own
   * unshared work is a fact about you rather than about the team.
   */
  myDrafts: number | null;
  /**
   * The name this domain's content declares - its MANIFEST's `domain_name`,
   * or its registered name where nothing declares one - or null when the
   * listing did not say. What every link elsewhere spells this domain with.
   */
  canonicalName: string | null;
  /**
   * Every former name this domain still answers to: an earlier local name, an
   * earlier canonical one, or one this listing did not say. A link spelled
   * with any of them still resolves here.
   */
  aliases: string[];
  /**
   * How this domain came by its registered name: `"explicit"` for one the
   * MANIFEST declares, `"derived"` for one taken from the folder or the
   * repository, or null for a legacy entry nothing has inferred yet, or for
   * a listing that predates the field.
   */
  nameOrigin: "explicit" | "derived" | null;
  /**
   * Whether another domain's local name here already holds this domain's own
   * canonical name, so a link spelled with it reaches that domain instead of
   * this one. Never names the other domain: a caller who may not see it must
   * not learn of it through this flag either.
   */
  shadowed: boolean;
  /**
   * Whether a rename has this domain paused right now, on this machine or
   * another live one sharing the same index. Always present, false for a
   * listing that predates the field.
   */
  renaming: boolean;
  /**
   * The rename a sync saw this domain's MANIFEST make (its `domain_name`
   * changed by hand) that nobody has finished or kept yet: the name links
   * were written with, the name the MANIFEST declares now and when the
   * change was seen. Null when there is no open question, and for a listing
   * that predates the field.
   */
  renamePending: RenamePending | null;
  /**
   * Whether this session cannot write into this domain right now, for any
   * reason: the domain is locked, the role only reads, or the account's
   * write list leaves it out. The row's `read_only`, which the server sends
   * only when it is true; false for a listing that predates it. It hides
   * write controls and says nothing about why: the lock a domain wears is
   * its `read_only` policy row (see `useDomainWritable`), never this.
   */
  writeBlocked: boolean;
  /**
   * Whether this session may drive this domain's share surfaces (its sync
   * status, the preview, the share, a withdrawal and a conflict): the
   * share routes' own gate, asked per domain. On a domain GitHub governs it
   * follows the GitHub role, so it can be true for an instance viewer.
   * Null for a listing that predates the field (before 0.30.0), and its
   * presence is also how a client knows the row's `read_only` follows the
   * GitHub role (see `mayWriteIn`): the mark is sent only when true, so it
   * cannot tell an older server from a writable row by itself.
   */
  mayShare: boolean | null;
  /**
   * Whether this session may start a sync of the domain by hand: an
   * instance admin or a manager of the domain. Such a session sees the team
   * sync card even where it may not share. False when the listing did not
   * say (an older server).
   */
  maySync: boolean;
  /**
   * Whether this session gets the history of an engram here: a signed-in
   * person, in a domain that is connected to GitHub. False when the listing
   * did not say (an older server).
   */
  history: boolean;
}

/** An open rename question on a domain, as the listing names it. */
export interface RenamePending {
  /** The name links in this domain were written with. */
  from: string;
  /** The name its MANIFEST declares now. */
  to: string;
  /** When this instance saw the change, as RFC 3339 text. */
  seenAt: string;
}

/** Read a row's `rename_pending`, or null when it is absent or malformed. */
function readRenamePending(value: unknown): RenamePending | null {
  const record = asObject(value);
  if (
    typeof record?.from !== "string" ||
    typeof record.to !== "string" ||
    typeof record.seen_at !== "string"
  ) {
    return null;
  }
  return { from: record.from, to: record.to, seenAt: record.seen_at };
}

/** A domain this machine offers from a connected server: listed, not served. */
export interface MountedDomain {
  /** Its name on this machine. */
  name: string;
  /** The connected server's short name. */
  source: string;
  /** The server's address. */
  sourceUrl: string;
  /** Its name on the server. */
  remoteName: string;
  /** Its page on the server's own Fluid, or null when the listing did not say. */
  webUrl: string | null;
}

/**
 * Whether a link is plain http or https with no credentials in it, the only
 * kind Fluid opens from an address a server sent.
 */
export function isWebLink(value: string): boolean {
  try {
    const { protocol, username, password } = new URL(value);
    return (
      (protocol === "https:" || protocol === "http:") &&
      username === "" &&
      password === ""
    );
  } catch {
    return false;
  }
}

/** Read one mounted domain, or null when it has no name or no source. */
function readMounted(value: unknown): MountedDomain | null {
  const record = asObject(value);
  const name = record?.name;
  const source = record?.source;
  if (typeof name !== "string" || name === "" || typeof source !== "string") {
    return null;
  }
  return {
    name,
    source,
    sourceUrl: typeof record?.source_url === "string" ? record.source_url : "",
    remoteName:
      typeof record?.remote_name === "string" ? record.remote_name : name,
    webUrl:
      typeof record?.web_url === "string" && isWebLink(record.web_url)
        ? record.web_url
        : null,
  };
}

/** Everything `GET /domains` says. */
export interface DomainListing {
  domains: DomainSummary[];
  /** The domains from connected servers, for an admin; empty otherwise. */
  mounted: MountedDomain[];
  /** The behavior rules that govern every domain on this instance. */
  behavior: string[];
}

/** Read one domain, or null when there is not even a name to key it by. */
function readDomain(value: unknown): DomainSummary | null {
  const record = asObject(value);
  const name = record?.name;
  if (typeof name !== "string" || name === "") {
    return null;
  }
  return {
    name,
    kind: typeof record?.kind === "string" ? record.kind : null,
    engrams:
      typeof record?.engrams === "number"
        ? Math.max(0, record.engrams - (record.has_manifest === true ? 1 : 0))
        : null,
    lastSync: typeof record?.last_sync === "string" ? record.last_sync : null,
    whenToUse: asStrings(record?.when_to_use),
    private: record?.private === true,
    review: typeof record?.review === "string" ? record.review : null,
    myDrafts: typeof record?.my_drafts === "number" ? record.my_drafts : null,
    canonicalName:
      typeof record?.canonical_name === "string" && record.canonical_name !== ""
        ? record.canonical_name
        : null,
    aliases: asStrings(record?.aliases),
    nameOrigin:
      record?.name_origin === "explicit" || record?.name_origin === "derived"
        ? record.name_origin
        : null,
    shadowed: record?.shadowed === true,
    renaming: record?.renaming === true,
    renamePending: readRenamePending(record?.rename_pending),
    writeBlocked: record?.read_only === true,
    mayShare: typeof record?.may_share === "boolean" ? record.may_share : null,
    maySync: record?.may_sync === true,
    history: record?.history === true,
  };
}

/** Read the listing out of whatever the server sent. */
export function readListing(payload: unknown): DomainListing {
  const record = asObject(payload);
  const domains = Array.isArray(record?.domains) ? record.domains : [];
  return {
    domains: domains
      .map(readDomain)
      .filter((domain): domain is DomainSummary => domain !== null),
    mounted: (Array.isArray(record?.mounted) ? record.mounted : [])
      .map(readMounted)
      .filter((m): m is MountedDomain => m !== null),
    behavior: asStrings(record?.behavior),
  };
}

/** The cache key of the domain listing. */
export const DOMAINS_QUERY_KEY = ["domains"] as const;

/** Fetch the domain listing. */
export async function fetchDomains(): Promise<DomainListing> {
  return readListing(await api<unknown>("/domains"));
}
