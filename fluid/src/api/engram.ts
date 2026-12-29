/**
 * One engram in full, as `GET /domains/{d}/engrams/{permalink}` answers it.
 *
 * The endpoint hands the engine's own read payload over unchanged, so this is
 * where that payload becomes something the screens can hold. Two of its habits
 * are worth knowing before reading the reader.
 *
 * The frontmatter is the parsed struct rather than the YAML as written: the
 * `type` key is `engram_type` there, and every key the model does not name is
 * kept verbatim under `extra`, which is where `salience` lives. Both are read
 * from either place, so a future engine that promotes one of them does not
 * quietly blank a field here.
 *
 * The reference lists say whether the index resolved each target, and never
 * where it resolved to: `{ domain, target }` is the text inside the brackets,
 * a title as often as a permalink. Turning that into a link takes the
 * neighborhood graph as well, which is why `wikilinks.ts` reads both.
 *
 * `checksum` is the version of the engram this app is holding, and the one a
 * later conditional write presents as `expected_checksum`. The response's
 * `ETag` carries this same checksum too, but versioned as
 * `"{checksum}-{server version}"` - a cache validator, not a second copy of
 * this field - so nothing here reads the header at all. It is kept on the
 * cached detail for the reason above.
 */

import { api, engramPath, openedInit } from "./client";
import {
  asArray,
  asNumber,
  asObject,
  asString,
  asStringMap,
  asStrings,
} from "./json";

/** Where a `[[Target]]` points, as the server parsed the brackets. */
export interface LinkTarget {
  /** The domain a `[[domain:Target]]` prefix named, or null for a bare one. */
  domain: string | null;
  /**
   * The target text: a title or a permalink, as it was written. For a
   * relative note link, the path it names, decoded and without its fragment.
   */
  target: string;
  /** Present for a relative Markdown link (`[p](../p-12.md)`), absent for a wikilink. */
  form?: "relative";
  /**
   * The display text of a `[[target|alias]]` wikilink, read from the bracket
   * text. The server keeps it out of the payload, since it never changes
   * where a link points.
   */
  alias?: string;
  /**
   * The heading a `[[target#heading]]` link names, without the `#`. Absent
   * when the link has none.
   */
  fragment?: string;
  /**
   * The target text with its `#` kept, tried as a whole title before the
   * heading split. The parser sets it; the payload sends it beside the target
   * (as the reference's `whole`) only when the split target and heading do not
   * write it back as it was, as for `[[C# Basics]]`.
   */
  whole?: string;
}

/** One parsed reference out of the body: a prose wikilink or a relation. */
export interface EngramReference {
  /** The one-based line it sits on, or null when the payload did not say. */
  line: number | null;
  /** The relation type, or null for a prose wikilink, which declares none. */
  relType: string | null;
  /** What it points at. */
  target: LinkTarget;
  /** Whether the index found something at the other end. */
  resolved: boolean;
  /**
   * Where a resolved relative note link lands, which its path cannot say:
   * the permalink of the engram at that path. Absent for a wikilink.
   */
  permalink?: string;
}

/** One observation bullet. */
export interface EngramObservation {
  /** The one-based line it sits on, or null when the payload did not say. */
  line: number | null;
  /** The bracket token it opens with, free form. */
  category: string | null;
  /** The text, with its trailing tags and context taken out. */
  content: string;
  /** Its trailing hashtags, without the `#`. */
  tags: string[];
  /** Its trailing parenthesized group, when it has one. */
  context: string | null;
}

/** One entry in the verification trail. */
export interface VerifiedEntry {
  /** The actor that checked the knowledge, absent on a legacy date. */
  by: string | null;
  /**
   * The model the verifying agent reported, or null where it reported none.
   * A person's verification never carries one.
   */
  model: string | null;
  /** When it was checked. */
  at: string | null;
}

/** The frontmatter fields the engram page presents. */
export interface EngramFrontmatter {
  /** The `type`, free form. */
  type: string | null;
  /** The `status`, free form. */
  status: string | null;
  /** The `description`, as the engine parsed it (block scalars included). */
  description: string | null;
  /** Its tags, in the order the source gave them. */
  tags: string[];
  /** Its `salience`, when it carries one. */
  salience: number | null;
  /** `recorded_at`, the day the engram was first written down, as written. */
  recordedAt: string | null;
  /** `valid_from`. Absent means it has always been valid. */
  validFrom: string | null;
  /** `valid_to`. Absent means it is valid forever. */
  validTo: string | null;
  /** `stale_after`, or the legacy `review_after` when only that is written. */
  staleAfter: string | null;
  /** The verification trail, oldest first. Empty when nothing verified it. */
  verified: VerifiedEntry[];
  /**
   * The actor out of `generated.by`, verbatim, or null when the engram records
   * no writer. An engram written before that key existed carries none, and
   * absence is absence rather than an unknown writer.
   */
  generatedBy: string | null;
  /**
   * The model out of `generated.model`: what produced the words, as the agent
   * that wrote them reported it, or null where the block names none. A block
   * written before the key existed carries none, and so does a person's.
   */
  generatedModel: string | null;
  /**
   * The display names of the people among the actors above, keyed by the
   * actor as written (`human:<login>`). The server sends it beside the
   * frontmatter, never inside it; absent where nobody has one.
   */
  actorDisplay?: Record<string, string>;
}

/** One of the capped inbound references the detail payload samples. */
export interface InboundRef {
  /** The domain the reference comes from. */
  domain: string | null;
  /** The path of the file it comes from. */
  path: string | null;
  /** `relation` or `link`. */
  kind: string | null;
}

/** One engram, as the page draws it. */
export interface EngramDetail {
  domain: string;
  permalink: string;
  /** Its title, falling back to the permalink when it has none. */
  title: string;
  /** Its `crystalline://` address. */
  url: string;
  /**
   * Its page in this app, as the server spelled it for the caller; `null`
   * where the server could not say.
   */
  webUrl: string | null;
  /** The file it lives in, for a file domain. */
  path: string | null;
  /** The markdown as written, frontmatter and all. */
  content: string;
  /**
   * The version of it this app is holding: the checksum half of the
   * response's `ETag`, which also carries the server's own version.
   */
  checksum: string | null;
  frontmatter: EngramFrontmatter;
  observations: EngramObservation[];
  /** Its `- rel_type [[Target]]` bullets. */
  relations: EngramReference[];
  /** The wikilinks in its prose. */
  links: EngramReference[];
  /** How many references point at it, across the whole index. */
  inboundCount: number;
  /** The capped sample of them the payload carries. */
  inboundRefs: InboundRef[];
  /** The nearest existing engrams a write found; empty when none or when the advisory is off. */
  similar: SimilarEngram[];
  /** What to do about them, in the server's words; null when `similar` is empty. */
  guidance: string | null;
  /**
   * Whether this is the reader's OWN draft rather than the page the domain
   * holds: true only on a domain that reviews changes, and only for the
   * account whose overlay the row is in. Absent everywhere else, which is
   * why it reads as false rather than as a missing key.
   *
   * What the editor needs it for is sharing: a draft is the only thing a
   * share-link can be minted on, because a link hands over work the team has
   * not seen and there is nothing to hand over about a page they all read.
   */
  draft: boolean;
  /**
   * Whose draft this is, when it is not the reader's own: the one payload key
   * that names another account, and it is only ever present at a path the
   * reader holds a share-link to.
   *
   * Null for everything else, which is nearly everything. What reads it is the
   * editor: a granted draft opened there must say whose work it is, and must
   * not offer to share a page the reader does not own.
   */
  draftOwner: string | null;
  /** The display name of `draftOwner`, when the account has one. */
  draftOwnerDisplay?: string | null;
  /**
   * How this page differs from what the team has, on a team domain that
   * takes changes directly: `added` (the team has no such page) or
   * `modified` (the team's copy differs). Null everywhere else, a reviewing
   * domain included, where `draft` is the answer instead.
   */
  localChange: "added" | "modified" | null;
}

/** One neighbour a write or save found itself close to. */
export interface SimilarEngram {
  domain: string;
  permalink: string;
  title: string;
  status: string;
  type: string;
}

/** The `crystalline://` address of one engram, which is what it is called. */
export function crystallineAddress(domain: string, permalink: string): string {
  return `crystalline://${domain}/${permalink}`;
}

/**
 * Read an address back apart, or null when it is not one.
 *
 * The other direction of {@link crystallineAddress}, and here beside it so the
 * one form an engram is named in is written down once. A screen that takes an
 * address from its URL needs the two halves back: the permalink is a path, so
 * the split is at the first slash and every slash after it stays in the
 * permalink.
 */
export function parseCrystallineAddress(
  address: string,
): { domain: string; permalink: string } | null {
  const scheme = "crystalline://";
  if (!address.startsWith(scheme)) {
    return null;
  }
  const rest = address.slice(scheme.length);
  const cut = rest.indexOf("/");
  if (cut <= 0) {
    return null;
  }
  const domain = rest.slice(0, cut);
  const permalink = rest.slice(cut + 1);
  return permalink === "" ? null : { domain, permalink };
}

/** The cache key of one engram. */
export function engramDetailKey(
  domain: string,
  permalink: string,
): readonly unknown[] {
  return ["engram", domain, permalink];
}

/** Read a `{ domain, target }` pair, or null when there is no target in it. */
function readTarget(value: unknown): LinkTarget | null {
  const record = asObject(value);
  const target = asString(record?.target);
  if (target === null) {
    return null;
  }
  const domain = asString(record?.domain);
  const fragment = asString(record?.fragment);
  const base: LinkTarget =
    record?.form === "relative"
      ? { domain, target, form: "relative" }
      : { domain, target };
  return fragment === null || fragment === "" ? base : { ...base, fragment };
}

/** Read one reference, or null when it names nothing to point at. */
function readReference(value: unknown): EngramReference | null {
  const record = asObject(value);
  const read = readTarget(record?.target);
  if (read === null) {
    return null;
  }
  const whole = asString(record?.whole);
  const target = whole === null || whole === "" ? read : { ...read, whole };
  const permalink = asString(record?.permalink);
  return {
    line: asNumber(record?.line),
    relType: asString(record?.rel_type),
    target,
    resolved: record?.resolved === true,
    ...(permalink === null ? {} : { permalink }),
  };
}

/** Read one observation, or null when it carries no text. */
function readObservation(value: unknown): EngramObservation | null {
  const record = asObject(value);
  const content = asString(record?.content);
  if (content === null) {
    return null;
  }
  return {
    line: asNumber(record?.line),
    category: asString(record?.category),
    content,
    tags: asStrings(record?.tags),
    context: asString(record?.context),
  };
}

/**
 * Read the verification trail.
 *
 * `last_verified` is the legacy spelling and records no actor, so it becomes an
 * entry with none rather than one attributed to nobody in particular. It is
 * read only when the current key is absent: an engram that has both is one
 * mid-migration, and the newer key is the one that was written last.
 */
function readVerified(record: Record<string, unknown> | null): VerifiedEntry[] {
  const entries = asArray(record?.verified)
    .map((value) => {
      const entry = asObject(value);
      const by = asString(entry?.by);
      const at = asString(entry?.at);
      const model = asString(entry?.model);
      return by === null && at === null ? null : { by, model, at };
    })
    .filter((entry): entry is VerifiedEntry => entry !== null);
  if (entries.length > 0) {
    return entries;
  }
  const legacy = asString(record?.last_verified);
  return legacy === null ? [] : [{ by: null, model: null, at: legacy }];
}

/** Read the frontmatter block. */
function readFrontmatter(
  payload: Record<string, unknown> | null,
): EngramFrontmatter {
  const record = asObject(payload?.frontmatter);
  const extra = asObject(record?.extra);
  return {
    // The parsed struct spells it `engram_type`; the descriptor beside it on
    // the payload spells it `type`, and either one is the engram's own type.
    type: asString(record?.engram_type) ?? asString(payload?.type),
    status: asString(record?.status) ?? asString(payload?.status),
    description: asString(record?.description)?.trim() || null,
    tags: asStrings(record?.tags),
    // An unmodelled key, so it arrives under `extra`. Read from the top level
    // too, in case a later engine promotes it to a field of its own.
    salience: asNumber(extra?.salience) ?? asNumber(record?.salience),
    recordedAt: asString(record?.recorded_at),
    validFrom: asString(record?.valid_from),
    validTo: asString(record?.valid_to),
    staleAfter: asString(record?.stale_after) ?? asString(record?.review_after),
    verified: readVerified(record),
    // Write provenance is a `{ by, at }` mapping, so the actor is a field
    // inside it rather than a key of its own.
    generatedBy: asString(asObject(record?.generated)?.by),
    // The model sits beside the actor inside the same mapping, and is left out
    // of a block whose writer reported none.
    generatedModel: asString(asObject(record?.generated)?.model),
    actorDisplay: asStringMap(payload?.actor_display),
  };
}

/**
 * One entry of the `similar` list, or null when it names no address.
 *
 * `domain` and `permalink` are the two fields a link needs; anything missing
 * either is dropped rather than rendered as a link to nowhere. `title` falls
 * back to the permalink, and `status`/`type` fall back to empty strings, the
 * same shape the rest of this reader gives an engram with no frontmatter.
 */
function readSimilar(value: unknown): SimilarEngram | null {
  const entry = asObject(value);
  const domain = asString(entry?.domain);
  const permalink = asString(entry?.permalink);
  if (domain === null || permalink === null) {
    return null;
  }
  return {
    domain,
    permalink,
    title: asString(entry?.title) ?? permalink,
    status: asString(entry?.status) ?? "",
    type: asString(entry?.type) ?? "",
  };
}

/**
 * Read a detail payload.
 *
 * `domain` and `permalink` are what was asked for, used when the payload does
 * not name them: everything on this screen is addressed by that pair, and a
 * page that lost it would link back to nowhere.
 */
export function readEngramDetail(
  payload: unknown,
  domain: string,
  permalink: string,
): EngramDetail {
  const record = asObject(payload);
  const where = asString(record?.domain) ?? domain;
  const slug = asString(record?.permalink) ?? permalink;
  const inbound = asObject(record?.inbound);
  const inboundRefs = asArray(inbound?.refs).map((value) => {
    const ref = asObject(value);
    return {
      domain: asString(ref?.domain),
      path: asString(ref?.path),
      kind: asString(ref?.kind),
    };
  });
  return {
    domain: where,
    permalink: slug,
    title: asString(record?.title) ?? slug,
    url: asString(record?.url) ?? crystallineAddress(where, slug),
    webUrl: asString(record?.web_url),
    path: asString(record?.path),
    content: asString(record?.content) ?? "",
    checksum: asString(record?.checksum),
    frontmatter: readFrontmatter(record),
    observations: asArray(record?.observations)
      .map(readObservation)
      .filter((entry): entry is EngramObservation => entry !== null),
    relations: asArray(record?.relations)
      .map(readReference)
      .filter((entry): entry is EngramReference => entry !== null),
    links: asArray(record?.links)
      .map(readReference)
      .filter((entry): entry is EngramReference => entry !== null),
    inboundCount: asNumber(inbound?.count) ?? inboundRefs.length,
    inboundRefs,
    similar: asArray(record?.similar)
      .map(readSimilar)
      .filter((entry): entry is SimilarEngram => entry !== null),
    guidance: asString(record?.guidance),
    draft: record?.draft === true,
    draftOwner: asString(record?.draft_owner),
    draftOwnerDisplay: asString(record?.draft_owner_display),
    localChange:
      record?.local_change === "added" || record?.local_change === "modified"
        ? record.local_change
        : null,
  };
}

/**
 * Fetch one engram in full. `opened` is for the page a person just opened,
 * never for a refetch or an editor.
 */
export async function fetchEngramDetail(
  domain: string,
  permalink: string,
  opened: boolean,
): Promise<EngramDetail> {
  const payload = await api<unknown>(
    engramPath(domain, permalink),
    openedInit(opened),
  );
  return readEngramDetail(payload, domain, permalink);
}
