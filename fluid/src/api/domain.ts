/**
 * The two things a domain screen reads besides its engrams: the MANIFEST it is
 * introduced by, and the tree it is navigated through.
 *
 * The split between the tree and the engram listing is the server's own, and
 * it is a split by shape rather than by subject: the tree answers one level -
 * the subfolders of a folder and the engrams directly in it, capped - while
 * the listing pages a folder or a filter without bound. So navigation reads
 * the tree and any list of engrams reads the listing, whichever of the two it
 * is a list of.
 */

import { api, encodeSegment } from "./client";
import type { EngramRow } from "./engrams";
import { isDomainManifestPath } from "../paths";
import { readEngramRow } from "./engrams";
import { asArray, asNumber, asObject, asString, asStrings } from "./json";

/** One folder of a domain: its subfolders, and the engrams sitting in it. */
export interface DomainTree {
  /** The domain this is a view of. */
  domain: string;
  /** The folder path, domain relative. The root is the empty string. */
  path: string;
  /**
   * The subfolder names directly below `path`. Never cut: the server derives
   * them from the paths themselves rather than from the rows that survived its
   * cap, so a level too big to draw still names every folder under it.
   */
  folders: string[];
  /**
   * How many engrams each of `folders` holds at any depth, the reader's
   * drafts included: the total the listing scoped to that folder reports.
   * Empty from a server that predates the field.
   */
  folderCounts: Record<string, number>;
  /** The engrams directly in this folder, up to the server's per-level cap. */
  engrams: EngramRow[];
  /**
   * Whether the level holds more engrams than `engrams` carries.
   *
   * The endpoint caps a level rather than answering with a folder of tens of
   * thousands, so a reader of this payload has to know the difference between
   * a folder and the first page of one.
   */
  truncated: boolean;
  /** How many engrams the level holds, cap or no cap. */
  total: number;
  /**
   * The permalink of the domain's MANIFEST, read off the row whose file is
   * the root `MANIFEST.md` the way the server names it, or null when this
   * level holds none (any level but the root, or a domain without one).
   */
  manifestPermalink: string | null;
}

/**
 * Read a browse payload.
 *
 * `truncated` and `total` are additive fields: a daemon that predates them
 * answered with everything the level held, which is exactly what an uncut
 * level of `engrams.length` rows means. That fallback is the one
 * `readEngramPage` uses for the same field, for the same reason.
 */
export function readTree(
  payload: unknown,
  domain: string,
  path: string,
): DomainTree {
  const record = asObject(payload);
  const engrams = asArray(record?.engrams)
    .map((entry) => readEngramRow(entry, domain))
    .filter((row): row is EngramRow => row !== null);
  const manifest =
    path === ""
      ? asArray(record?.engrams).find((entry) => {
          const file = asString(asObject(entry)?.path);
          return file !== null && isDomainManifestPath(file);
        })
      : undefined;
  return {
    domain: asString(record?.domain) ?? domain,
    path,
    folders: asStrings(record?.folders),
    folderCounts: readFolderCounts(record?.folder_counts),
    engrams,
    truncated: record?.truncated === true,
    total: asNumber(record?.total) ?? engrams.length,
    manifestPermalink: asString(asObject(manifest)?.permalink),
  };
}

/** The per-folder counts, keeping only names that carry a number. */
function readFolderCounts(value: unknown): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const [name, n] of Object.entries(asObject(value) ?? {})) {
    const count = asNumber(n);
    if (count !== null) {
      counts[name] = count;
    }
  }
  return counts;
}

/** The cache key of every folder of one domain, which is what a write moves. */
export function domainTreeKey(domain: string): readonly unknown[] {
  return ["domain-tree", domain];
}

/** The cache key of one folder of one domain. */
export function treeKey(domain: string, path: string): readonly unknown[] {
  return [...domainTreeKey(domain), path];
}

/**
 * How long a folder of the tree stays fresh.
 *
 * A minute, because a tree is the shape of a domain rather than its contents:
 * it moves when somebody creates, moves or retires an engram, and those three
 * invalidate it by hand (see the dialog bodies). Without this, every window
 * focus refetched every open level of every tree on screen - the sidebar's and
 * the folder picker's at once - which is a burst of requests for an answer
 * that almost never changed between two glances at the same window.
 */
export const TREE_STALE_TIME = 60_000;

/**
 * One folder of a domain, as a query: the key, the fetch and the freshness in
 * one place, so the three screens that walk this tree cannot drift apart on
 * any of the three.
 */
export function treeQuery(domain: string, path: string) {
  return {
    queryKey: treeKey(domain, path),
    queryFn: () => fetchTree(domain, path),
    staleTime: TREE_STALE_TIME,
  };
}

/** Fetch one folder of a domain. The root is the empty path. */
export async function fetchTree(
  domain: string,
  path: string,
): Promise<DomainTree> {
  const query = new URLSearchParams();
  if (path !== "") {
    query.set("path", path);
  }
  const suffix = query.size > 0 ? `?${query.toString()}` : "";
  const payload = await api<unknown>(
    `/domains/${encodeSegment(domain)}/tree${suffix}`,
  );
  return readTree(payload, domain, path);
}

/** The cache key of one domain's MANIFEST. */
export function manifestKey(domain: string): readonly unknown[] {
  return ["domain-manifest", domain];
}

/** A bullet the core crate flagged, kept verbatim beside why. */
export interface ManifestProblem {
  /** The category, in snake case: `malformed`, `unknown_type`, ... */
  kind: string;
  /** The bullet as written, without its dash. */
  bullet: string;
  /** Why it was flagged, in the crate's words. */
  reason: string;
}

/**
 * The MANIFEST's features as the server reads them out of the source.
 *
 * Nothing here is interpreted a second time: the server parsed it, the
 * panels show it, and a change goes through the editor. `null` for the two
 * optional sections means the MANIFEST has no such section.
 */
/** One artifact a domain ships, with the author's optional mark. */
export interface ProvisioningArtifact {
  key: string;
  /** `skills`, `commands`, `agents` or `mcps`. */
  kind: string;
  name: string;
  optional: boolean;
}

export interface ManifestSections {
  scope: string[];
  whenToUse: string[];
  /** Which of the two an agent reads, or `none` when both are empty. */
  routing: "when_to_use" | "scope" | "none";
  /** The required sections the MANIFEST lacks: `Scope`, `When to Use`. */
  missing: string[];
  provisioning: {
    decls: { kind: string; path: string }[];
    problems: ManifestProblem[];
    /**
     * What the declared folders ship on the server's disk. No on or off:
     * each machine decides that for itself. Empty from an older server.
     */
    artifacts: ProvisioningArtifact[];
  } | null;
  tagAliases: {
    decls: { alias: string; canonical: string }[];
    problems: ManifestProblem[];
  } | null;
  /**
   * Every MANIFEST configuration key the server's registry knows, with what
   * this MANIFEST declares beside it. Empty for a MANIFEST that did not
   * parse: a document nobody can read declares nothing.
   */
  policies: PolicyView[];
  /**
   * Every MANIFEST section that carries meaning, with a line on what it does
   * and an example a person can save as it stands. Sent whether or not this
   * MANIFEST declares them, and sent for one that did not parse: the point is
   * to show what CAN be configured. Empty from a daemon that predates them,
   * which is the case each reader falls back from.
   */
  starters: StarterStanza[];
  /**
   * A whole MANIFEST for a domain that has none worth the name: the same
   * scaffold the CLI writes, named for this domain, frontmatter and all.
   * Empty from a daemon that predates it.
   */
  starterDocument: string;
}

/** One startable MANIFEST section, as the server's registry describes it. */
export interface StarterStanza {
  /** The H2 heading, as the parser matches it. */
  section: string;
  /** One line, present tense: what the section does. */
  meaning: string;
  /** Markdown that parses as it stands, ready to be seeded into the editor. */
  example: string;
}

/** One MANIFEST policy key, as the registry describes it beside what this MANIFEST says. */
export interface PolicyView {
  key: string;
  /**
   * `"choice"` (a closed set, drawn as a dropdown) or `"text"` (free text,
   * never this card's select: `domain_name` changes through a rename,
   * `reflection_home` is filled in by the server). Defaults to `"choice"` for a daemon that predates
   * this field, the shape every row had before it existed.
   */
  kind: "choice" | "text";
  /** As the frontmatter writes it, or null when the key is absent. */
  declared: string | null;
  /**
   * The value that holds: absent and unrecognized both fall to `default` for
   * a `"choice"` key. For `domain_name`, an absent or invalid declaration
   * falls to this domain's local name instead; any other `"text"` key is
   * empty when nothing is set.
   */
  effective: string;
  /** The values this key takes, in display order. Empty for a `"text"` key. */
  values: string[];
  default: string;
  meaning: string;
  /** Who may change it: a manager of the domain (its owner and an admin included), or an admin alone. */
  changedBy: "manager" | "admin";
}

/** A MANIFEST as the domain page reads it. */
export interface ManifestView {
  /** The markdown as written; empty when the MANIFEST carries nothing. */
  markdown: string;
  /**
   * True when the domain has no MANIFEST yet: the markdown is empty and the
   * checksum is the empty text's, so a save under it creates the file. False
   * from a daemon that predates the field, which answered such a domain 404.
   */
  missing: boolean;
  /**
   * The features the server read out of it, or null when the server sent
   * none: an older daemon answers the markdown alone, and the page draws
   * the document without the panels rather than panels that say nothing.
   */
  sections: ManifestSections | null;
}

function readProblems(value: unknown): ManifestProblem[] {
  return asArray(value).flatMap((entry) => {
    const record = asObject(entry);
    const kind = asString(record?.kind);
    const bullet = asString(record?.bullet);
    const reason = asString(record?.reason);
    return kind !== null && bullet !== null && reason !== null
      ? [{ kind, bullet, reason }]
      : [];
  });
}

/**
 * The registry rows, dropped one by one where a row says nothing.
 *
 * A row is its key and what holds; without either there is no line to draw,
 * so it goes rather than being drawn as a blank. A `"text"` key is the one
 * exception: an empty value is what holds for a text key nothing has set
 * (`reflection_home` before Reflection is switched on), so it is kept and
 * the card says "not set". The three describing fields
 * have quiet defaults instead: a row that carries no `default` is read as
 * declaring that what holds IS the default, which is true of every key
 * nobody wrote in the frontmatter.
 */
function readPolicies(value: unknown): PolicyView[] {
  return asArray(value).flatMap((entry) => {
    const record = asObject(entry);
    const key = asString(record?.key);
    const kind = asString(record?.kind) === "text" ? "text" : "choice";
    const effective =
      kind === "text" && record?.effective === ""
        ? ""
        : asString(record?.effective);
    if (key === null || effective === null) {
      return [];
    }
    return [
      {
        key,
        kind,
        declared: asString(record?.declared),
        effective,
        values: asStrings(record?.values),
        default: asString(record?.default) ?? effective,
        meaning: asString(record?.meaning) ?? "",
        changedBy:
          asString(record?.changed_by) === "admin" ? "admin" : "manager",
      },
    ];
  });
}

/**
 * The startable sections, dropping a row that carries no section name for the
 * reason `readPolicies` drops a row with no key: there is no box to head
 * without one. The two describing fields fall back to empty, which every
 * reader of them treats as nothing to say.
 */
function readStarters(value: unknown): StarterStanza[] {
  return asArray(value).flatMap((entry) => {
    const record = asObject(entry);
    const section = asString(record?.section);
    return section === null
      ? []
      : [
          {
            section,
            meaning: asString(record?.meaning) ?? "",
            example: asString(record?.example) ?? "",
          },
        ];
  });
}

/** Read the `sections` member of a manifest payload, or null when it is not there. */
export function readManifestSections(value: unknown): ManifestSections | null {
  const record = asObject(value);
  if (record === null) {
    return null;
  }
  const routing = record.routing;
  const provisioning = asObject(record.provisioning);
  const aliases = asObject(record.tag_aliases);
  return {
    scope: asStrings(record.scope),
    whenToUse: asStrings(record.when_to_use),
    routing:
      routing === "when_to_use" || routing === "scope" ? routing : "none",
    missing: asStrings(record.missing),
    provisioning:
      provisioning === null
        ? null
        : {
            decls: asArray(provisioning.decls).flatMap((entry) => {
              const decl = asObject(entry);
              const kind = asString(decl?.kind);
              const path = asString(decl?.path);
              return kind !== null && path !== null ? [{ kind, path }] : [];
            }),
            problems: readProblems(provisioning.problems),
            artifacts: asArray(provisioning.artifacts).flatMap((entry) => {
              const artifact = asObject(entry);
              const key = asString(artifact?.key);
              const kind = asString(artifact?.kind);
              const name = asString(artifact?.name);
              return key !== null && kind !== null && name !== null
                ? [{ key, kind, name, optional: artifact?.optional === true }]
                : [];
            }),
          },
    tagAliases:
      aliases === null
        ? null
        : {
            decls: asArray(aliases.decls).flatMap((entry) => {
              const decl = asObject(entry);
              const alias = asString(decl?.alias);
              const canonical = asString(decl?.canonical);
              return alias !== null && canonical !== null
                ? [{ alias, canonical }]
                : [];
            }),
            problems: readProblems(aliases.problems),
          },
    policies: readPolicies(record.policies),
    starters: readStarters(record.starters),
    starterDocument: asString(record.starter_document) ?? "",
  };
}

/**
 * Fetch a domain's MANIFEST: the markdown, and the features the server read
 * out of it.
 *
 * Answers an empty markdown for a domain whose MANIFEST carries nothing,
 * which a caller shows the same way it shows a missing one: there is nothing
 * to read either way.
 */
export async function fetchManifest(domain: string): Promise<ManifestView> {
  const payload = await api<unknown>(
    `/domains/${encodeSegment(domain)}/manifest`,
  );
  const record = asObject(payload);
  return {
    markdown: asString(record?.markdown) ?? "",
    missing: record?.missing === true,
    sections: readManifestSections(record?.sections),
  };
}

/** A manifest with the version token an edit of it needs. */
export interface ManifestDetail {
  markdown: string;
  /**
   * True when the domain has no MANIFEST yet: the markdown is empty and the
   * checksum is the empty text's, so a save under it creates the file. False
   * from a daemon that predates the field, which answered such a domain 404.
   */
  missing: boolean;
  /** sha256 of the markdown, the manifest save's If-Match token. */
  checksum: string | null;
  /**
   * The features the server read out of it, or null from a daemon that sends
   * none. Read here as well as in `fetchManifest` because it is one endpoint
   * answering both: the editor needs the startable sections to seed one into
   * the buffer, and a second round trip for a list it was already sent would
   * be a request made to avoid a field.
   */
  sections: ManifestSections | null;
}

/**
 * The cache key of one domain's MANIFEST detail read - a different shape
 * from `manifestKey`, and its own key rather than a reuse of it: the plain
 * `fetchManifest` DomainHome reads answers with the markdown plus the
 * sections the server read out of it, and a detail read landing under the
 * same key would overwrite it with a shape the plain reader cannot parse the
 * checksum out of.
 */
export function manifestDetailKey(domain: string): readonly unknown[] {
  return ["domain-manifest-detail", domain];
}

/** Fetch a domain's MANIFEST with its checksum, for editing. */
export async function fetchManifestDetail(
  domain: string,
): Promise<ManifestDetail> {
  const payload = await api<unknown>(
    `/domains/${encodeSegment(domain)}/manifest`,
  );
  const record = asObject(payload);
  return {
    markdown: asString(record?.markdown) ?? "",
    checksum: asString(record?.checksum),
    missing: record?.missing === true,
    sections: readManifestSections(record?.sections),
  };
}

/**
 * Save a MANIFEST verbatim, guarded by the checksum it is based on.
 *
 * `keepName` answers the question a changed `domain_name` raises: the text is
 * saved as typed, the old name stays as an alias and no rename question is
 * left behind.
 *
 * In a domain that reviews changes the save is the caller's draft: `draft` is
 * true and `markdown` and `checksum` are the draft's, so the next save is
 * guarded by it.
 */
export async function saveManifest(
  domain: string,
  markdown: string,
  checksum: string,
  opts: { keepName?: boolean } = {},
): Promise<ManifestDetail & { draft: boolean }> {
  const payload = await api<unknown>(
    `/domains/${encodeSegment(domain)}/manifest`,
    {
      method: "PUT",
      headers: { "If-Match": `"${checksum}"` },
      body: JSON.stringify(
        opts.keepName === true ? { markdown, rename: "keep" } : { markdown },
      ),
    },
  );
  const record = asObject(payload);
  return {
    markdown: asString(record?.markdown) ?? markdown,
    checksum: asString(record?.checksum),
    missing: record?.missing === true,
    sections: readManifestSections(record?.sections),
    // Said only when the server said it: in a domain that reviews changes the
    // save is the caller's draft, and the answer carries that draft.
    draft: record?.draft === true,
  };
}

/** What a policy write answers: the manifest as it now reads, and whether that is the caller's draft. */
export interface PolicyWrite {
  markdown: string;
  checksum: string | null;
  sections: ManifestSections | null;
  /** True in a domain that reviews changes: the write is the caller's draft of the MANIFEST. */
  draft: boolean;
  /**
   * What the switch changed besides the line, to show as given: today only a
   * Reflection switched off on a GitHub-connected domain says something
   * ("share changes" then offers the files in `reflections/` as engram
   * changes). Never set together with `draft`.
   */
  note: string | null;
}

/**
 * Set one or more MANIFEST policy keys.
 *
 * No `If-Match`: the server rewrites one keyed line under its own
 * compare-and-write, and a whole-document save from a stale editor afterwards
 * still gets the PUT's 412.
 */
export async function setDomainPolicies(
  domain: string,
  changes: Record<string, string>,
): Promise<PolicyWrite> {
  const payload = await api<unknown>(
    `/domains/${encodeSegment(domain)}/manifest`,
    {
      method: "PATCH",
      body: JSON.stringify(changes),
    },
  );
  const record = asObject(payload);
  return {
    markdown: asString(record?.markdown) ?? "",
    checksum: asString(record?.checksum),
    sections: readManifestSections(record?.sections),
    // Said only when the server said it: an ordinary domain's answer carries
    // no such key, and the write landed in the domain itself.
    draft: record?.draft === true,
    note: asString(record?.note),
  };
}
