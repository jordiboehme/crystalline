//! Tool and command parameter structs.
//!
//! These are shared by the MCP tool router (each tool takes one
//! `Parameters<T>`) and the CLI data commands (which build the same structs from
//! flags) and are consumed by the [`crate::engine::Engine`]. They derive
//! `Deserialize` for the wire form and `JsonSchema` so the MCP input schemas are
//! generated from the doc comments here. Required fields have no default;
//! optional fields are `Option` and defaulted in the engine so the defaults are
//! documented in one place.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Deserialize a field that may be missing, `null` or a real value, mapping
/// both an absent key and an explicit `null` to `T::default()`. Paired with
/// `#[serde(default)]` (which covers the missing key) so a bare `Vec`/`BTreeMap`
/// param still tolerates the `null` that some clients and the CLI send for an
/// empty list, while the generated schema stays a plain `array`/`object` rather
/// than a `["array", "null"]` union.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// `configure`'s `set`: a missing or null object is empty, and a number or a
/// boolean value is read as its string form, so `{"token_budget": 4000}`
/// means `{"token_budget": "4000"}`. The schema still advertises string
/// values. A list or an object is refused with a sentence that says what to
/// write.
fn scalar_strings<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<BTreeMap<String, serde_json::Value>>::deserialize(deserializer)?;
    raw.unwrap_or_default()
        .into_iter()
        .map(|(key, value)| {
            let text = match value {
                serde_json::Value::String(text) => text,
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => {
                    return Err(serde::de::Error::custom(
                        "set values are strings: write \"4000\"",
                    ));
                }
            };
            Ok((key, text))
        })
        .collect()
}

/// Parameters for `write_engram`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WriteParams {
    /// The target domain. Required; there is no default domain for writes.
    pub domain: String,
    /// The engram title. Used for the filename slug and for `[[Title]]` linking.
    /// Required for an engram; leave it out with `path`, which writes a file.
    #[serde(default)]
    pub title: String,
    /// The markdown body. Observations `- [category] text` and relations
    /// `- rel_type [[Target]]` in the body are parsed and indexed. Required
    /// for an engram. A frontmatter block at its top is merged into the
    /// engram's frontmatter: parameters win, and engine-owned keys are
    /// ignored and named in the receipt. With `path`: the file's text, for a
    /// text file (svg, txt, csv, json, yaml, toml, xml); send any other file
    /// as `base64` instead.
    #[serde(default)]
    pub content: Option<String>,
    /// Upload a file instead of writing an engram: its path under `assets/`,
    /// for example `assets/diagrams/flow.svg`, ending in an allowed extension
    /// (png, jpg, gif, webp, svg, pdf, pptx, docx, xlsx, odp, odt, ods, txt,
    /// log, csv, json, yaml, toml, xml). Pass exactly one of `content` (text)
    /// or `base64` (bytes), at most 10 MiB. `title`, `folder`, `type`,
    /// `tags`, `status` and `metadata` do not apply to a file. A file already
    /// at the path is refused unless `overwrite` is true, which replaces it.
    /// Reference it from an engram as `![alt](assets/...)`.
    #[serde(default)]
    pub path: Option<String>,
    /// With `path`: the file's bytes, base64 encoded (standard alphabet).
    /// Use it for a picture, a PDF or an office file; a text file may come
    /// as `content` or as `base64`.
    #[serde(default)]
    pub base64: Option<String>,
    /// A domain-relative subfolder to place the engram in. Defaults to the
    /// root. The folder becomes the engram's permalink prefix, so a topic
    /// filed under one is reachable as the `build_context` glob
    /// `crystalline://domain/folder/*`.
    #[serde(default)]
    pub folder: Option<String>,
    /// The engram `type`. Defaults to `engram`. Recommended values: engram,
    /// guide, decision, architecture, runbook, reference (guidance, not enforced).
    #[serde(rename = "type", default)]
    pub engram_type: Option<String>,
    /// Tags, lowercase-with-hyphens. At least one is recommended.
    #[serde(default, deserialize_with = "null_as_default")]
    pub tags: Vec<String>,
    /// Lifecycle `status`. Defaults to `stable`. Recommended values: stable,
    /// implemented, draft, proposed, idea, poc, open, deprecated, superseded,
    /// archived, legacy (guidance so an agent can tell an idea apart from
    /// settled fact).
    /// `current` is the legacy alias for `stable` and means the same thing; a
    /// status filter on either word matches engrams carrying either.
    #[serde(default)]
    pub status: Option<String>,
    /// Extra frontmatter keys, preserved verbatim and filterable. Temporal
    /// bounds go here: valid_from, valid_to, source_date and stale_after (when
    /// the knowledge is due a re-check) must be plain ISO dates (YYYY-MM-DD);
    /// any other value fails the write, while an explicit null or a sentinel
    /// far-future date is dropped. A verification goes here too, as
    /// verified: { by: `<actor>`, at: `<RFC 3339 instant>` } or a list of those.
    /// The write provenance keys generated and timestamp are engine-owned and
    /// are ignored when passed here, as are type, title, permalink, tags,
    /// status and recorded_at, which have their own parameters.
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Replace the engram that already answers to this permalink instead of
    /// erroring. It is replaced in its own file, whatever that file is
    /// called; an engram that lives in another folder is refused (move it
    /// with move_engram first). With `path`: replace the file already at
    /// that path; without it a file there is refused.
    #[serde(default)]
    pub overwrite: bool,
    /// The checksum from a prior `read_engram`, guarding an overwrite against
    /// a change since it was read: the write is refused as a conflict if the
    /// engram changed or is gone, whichever storage kind holds it. Pass it
    /// with overwrite. Not for a file upload with `path`. Omit for
    /// last-write-wins.
    #[serde(default)]
    pub expected_checksum: Option<String>,
    /// Your model id, for example claude-opus-5; recorded beside who wrote it
    /// so a reader can weigh the page. Omit it only if you do not know it.
    #[serde(default)]
    pub model: Option<String>,
    /// A draft share-link somebody handed you (`dl_...`), to work inside the
    /// draft it opens instead of writing your own copy. Pass it when you were
    /// given a link and mean to compose into its author's draft: it binds the
    /// link to this account and opens the draft for this connection, and the
    /// write then lands in that author's copy, where they review it. How long
    /// that lasts depends on how you are connected: a stdio server or an MCP
    /// session keeps it until the session ends, and a sessionless HTTP
    /// connection keeps it for 30 minutes after your last call about that
    /// draft. A write at any other page while inside a draft is refused, so
    /// leave it out unless this call is about the shared page.
    #[serde(default)]
    pub share_link: Option<String>,
}

/// Parameters for `read_engram`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ReadParams {
    /// A bare permalink, title or `crystalline://` URL. Without the scheme
    /// the identifier is domain-relative: never prefix it with a domain name.
    /// A file path is not an identifier: a miss names the permalink it
    /// probably meant. The one exception is an attachment: a path under
    /// `assets/` (with `domain`) returns that file itself, its mime, size
    /// and sha256 with `text` for a text file and `base64` otherwise.
    #[serde(alias = "permalink")]
    pub identifier: String,
    /// Restrict resolution to this domain. Required for a file under
    /// `assets/`.
    #[serde(default)]
    pub domain: Option<String>,
    /// A draft share-link somebody handed you (`dl_...`), to read the draft it
    /// opens rather than the page the domain holds. Pass it the first time you
    /// are given one and on any later read of that draft; it binds the link to
    /// this account and opens the draft for this connection, so a later
    /// `edit_engram` of that page lands in its author's copy. How long that
    /// lasts depends on how you are connected: a stdio server or an MCP
    /// session keeps it until the session ends, and a sessionless HTTP
    /// connection keeps it for 30 minutes after your last call about that
    /// draft. Pass the link again whenever an edit is refused as unjoined.
    /// Leave it out everywhere else - an ordinary read never needs one, and a
    /// link you may only READ still opens the draft for reading.
    #[serde(default)]
    pub share_link: Option<String>,
    /// Also return the pictures the engram links to (png, jpeg, gif, webp) as
    /// image content, so you can look at them. At most 8 pictures and 5 MiB
    /// in all; the rest stay resource links. Pass it when a picture is marked
    /// as needing vision. A domain from a connected server returns them
    /// too, read from that server. For an
    /// identifier under assets/ it decides how a picture comes back: left
    /// out or true, as an image block with no base64; false, as base64 in
    /// the JSON with no image block. To copy a picture, read it with false,
    /// then write_reflection write_asset (or write_engram path) with that
    /// base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_images: Option<bool>,
}

/// Parameters for `edit_engram`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct EditParams {
    /// A bare permalink, title or `crystalline://` URL. Without the scheme
    /// the identifier is domain-relative: never prefix it with a domain name.
    /// A file path is not an identifier: a miss names the permalink it
    /// probably meant.
    #[serde(alias = "permalink")]
    pub identifier: String,
    /// The engram's domain.
    pub domain: String,
    /// One of append, prepend, find_replace, replace_section,
    /// insert_before_section, insert_after_section, set_frontmatter.
    pub operation: String,
    /// The content to add or the replacement text. For the section operations
    /// this is the section body; the heading line stays, so never repeat it
    /// (a repeated heading is dropped). Required by every operation except
    /// set_frontmatter, which takes key and value instead.
    #[serde(default)]
    pub content: Option<String>,
    /// The frontmatter field to assign, for set_frontmatter. tags and sources
    /// take values (a list); status, valid_from, valid_to, stale_after,
    /// source_date, resource, source_version, salience, verified and
    /// evolve_ack take value, and so do name and version on a skill engram
    /// (type: skill).
    /// No other key is settable here: type, title, permalink, recorded_at and
    /// the generated provenance block carry identity and provenance.
    #[serde(default)]
    pub key: Option<String>,
    /// The whole new list, for set_frontmatter on tags or sources: read the
    /// engram, then pass every entry it should carry. A tag is folded to
    /// lowercase-with-hyphens and deduplicated, and a tag that cannot be
    /// folded is refused by name. A location in sources is trimmed and kept
    /// exactly as spelled, repeats kept once, and one whose JSON is over 1024
    /// bytes is refused by its position, since a $contains filter could not
    /// find it. An empty list removes the key.
    #[serde(default)]
    pub values: Option<Vec<String>>,
    /// The value to assign, for set_frontmatter. Omit it (or pass null) to
    /// remove the field, which is how a valid_to that should never have been
    /// set is cleared; status cannot be removed, since every engram needs one.
    /// The four date keys take a plain ISO date (YYYY-MM-DD), resource and
    /// source_version take plain text, salience a number from 0 to 10. verified
    /// is the exception: it never removes, it stamps a
    /// verification record `{ by, at }` with the current instant, taking the
    /// value as the verifying actor and falling back to the caller's own
    /// identity when it is omitted. evolve_ack takes a rule id optionally
    /// followed by a note ("V101" or "V101 lineage citation, keep") and records
    /// that the finding is intentional; the server computes what evidence it
    /// was given for.
    #[serde(default)]
    pub value: Option<String>,
    /// The section heading path for the *_section operations, for example
    /// `## API > ### Auth`. Subsections are kept unless include_subsections.
    #[serde(default)]
    pub section: Option<String>,
    /// The text to find, for find_replace.
    #[serde(default)]
    pub find_text: Option<String>,
    /// The exact number of replacements expected; find_replace errors on a
    /// mismatch instead of editing.
    #[serde(default)]
    pub expected_replacements: Option<usize>,
    /// Replace deeper subsections too when replacing a section.
    #[serde(default)]
    pub include_subsections: bool,
    /// The checksum from a prior `read_engram`, guarding the edit against a
    /// change since it was read: the edit is refused as a conflict if the
    /// content changed, whichever storage kind holds it. Omit for
    /// last-write-wins.
    #[serde(default)]
    pub expected_checksum: Option<String>,
    /// Your model id, for example claude-opus-5; recorded beside who wrote it
    /// so a reader can weigh the page. Omit it only if you do not know it.
    #[serde(default)]
    pub model: Option<String>,
    /// The pair an `evolve_ack` assignment names, for the one rule that is
    /// acknowledged per pair rather than per engram.
    ///
    /// Never on the wire - `serde(skip)` keeps it out of the deserialized body
    /// and out of the tool schema alike. An agent setting frontmatter says
    /// which rule it is ruling intentional and the server works out what that
    /// rule is firing on; this is how the REST acknowledgment route passes on
    /// the pair a person's client named, where the row they clicked is the one
    /// they meant and nothing else can tell the server which of two it was.
    #[serde(skip)]
    pub ack_scope: Option<String>,
    /// A draft share-link somebody handed you (`dl_...`), to edit the draft it
    /// opens instead of your own copy of the page. Pass it when you were given
    /// a link and mean to compose into its author's draft: it binds the link
    /// to this account and opens the draft for this connection, and the edit
    /// then lands in that author's copy, where they review it. How long that
    /// lasts depends on how you are connected: a stdio server or an MCP
    /// session keeps it until the session ends, and a sessionless HTTP
    /// connection keeps it for 30 minutes after your last call about that
    /// draft - pass the link again whenever an edit is refused as unjoined. An
    /// edit of any other page while inside a draft is refused, so leave it out
    /// unless this call is about the shared page.
    #[serde(default)]
    pub share_link: Option<String>,
}

/// Parameters for `save_engram`, the full-document save behind the HTTP PUT.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct SaveParams {
    /// The engram's domain.
    pub domain: String,
    /// A bare permalink, title or `crystalline://` URL. Without the scheme
    /// the identifier is domain-relative: never prefix it with a domain name.
    /// A file path is not an identifier: a miss names the permalink it
    /// probably meant.
    #[serde(alias = "permalink")]
    pub identifier: String,
    /// The complete markdown text, frontmatter included, written as sent
    /// apart from its line endings, which are stored as LF.
    pub content: String,
    /// The checksum from the read this save is based on. The save is refused
    /// as a conflict when the stored version no longer matches, on file and
    /// virtual domains alike.
    pub expected_checksum: String,
}

/// Parameters for `retire_engram`, the guided retirement behind the HTTP
/// retire action.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct RetireParams {
    /// The engram's domain.
    pub domain: String,
    /// A bare permalink, title or `crystalline://` URL, domain-relative.
    #[serde(alias = "permalink")]
    pub identifier: String,
    /// The retirement status: deprecated, superseded or archived. This guided
    /// flow accepts exactly these three; any other status goes through the
    /// ordinary save path.
    pub status: String,
    /// The successor's permalink or title in the same domain. Wires the
    /// superseded_by / supersedes relation pair. Required when status is
    /// superseded (T005 would flag the result otherwise), refused for the
    /// other two.
    #[serde(default)]
    pub successor: Option<String>,
    /// The date validity ends, plain ISO (YYYY-MM-DD). Omitted means the end
    /// date is unknown, never a sentinel.
    #[serde(default)]
    pub valid_to: Option<String>,
}

/// Parameters for `split_engram`, the atomic move of part of an engram into a
/// new one.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct SplitParams {
    /// The source engram's domain. The new engram lands in the same domain.
    pub domain: String,
    /// The source engram: a bare permalink, title or `crystalline://` URL,
    /// domain-relative.
    #[serde(alias = "permalink")]
    pub identifier: String,
    /// The new engram's title. Slugified into its permalink, as write_engram
    /// slugifies one.
    pub title: String,
    /// A domain-relative subfolder for the new engram. Defaults to the domain
    /// root, whatever folder the source sits in.
    #[serde(default)]
    pub folder: Option<String>,
    /// The observation bullets to move, by the one-based line numbers
    /// read_engram reports. Every line must be an observation bullet on the
    /// source.
    #[serde(default, deserialize_with = "null_as_default")]
    pub observations: Vec<usize>,
    /// The sections to move, by heading path (`## API > ### Auth`), the same
    /// form edit_engram accepts. A section moves with its heading and every
    /// deeper subsection under it.
    #[serde(default, deserialize_with = "null_as_default")]
    pub sections: Vec<String>,
    /// The checksum from a prior read of the source, guarding the split
    /// against a change since that read: both writes are refused as a conflict
    /// if the source changed. Omit for last-write-wins: the split is applied
    /// to the newest text of the source, and refused as a conflict only when
    /// the lines it moves changed since it read them.
    #[serde(default)]
    pub expected_checksum: Option<String>,
}

/// Parameters for `move_engram`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MoveParams {
    /// A bare permalink, title or `crystalline://` URL. Without the scheme
    /// the identifier is domain-relative: never prefix it with a domain name.
    /// A file path is not an identifier: a miss names the permalink it
    /// probably meant.
    pub identifier: String,
    /// The engram's current domain.
    pub domain: String,
    /// The new domain-relative path (with or without the `.md` suffix). Pass
    /// the engram's own current path to change only its permalink.
    pub destination: String,
    /// Move to a different domain. The moved engram's bare links and
    /// relations that resolved in the domain it leaves gain that domain's
    /// prefix, `[[domain:permalink]]`, so they still resolve; a prefix that
    /// names the destination is dropped. The receipt's `links_dead` names any
    /// of its links that does not resolve after the move.
    #[serde(default)]
    pub destination_domain: Option<String>,
    /// The permalink the engram answers to after the move. Omit it and the
    /// permalink follows the move when it was in step with the old path (the
    /// path's own slug) and stays when it was a deliberate custom one. "path"
    /// derives it from the destination path, which is how an engram whose
    /// permalink drifted off its folder is repaired: destination = its own
    /// path, permalink = "path". "keep" keeps the current permalink whatever
    /// it is. Any other value is that permalink: a domain-relative slug such
    /// as projects/velog/alpha, with no crystalline:// scheme and no domain
    /// prefix. Refused when another engram in the destination domain already
    /// answers to it.
    #[serde(default)]
    pub permalink: Option<String>,
    /// Rewrite every reference to the moved engram when its address changes:
    /// `[[old]]` and `[[domain:old]]` links, relations and `crystalline://domain/old`
    /// URLs (a #fragment is kept), in every domain you may write. A relative
    /// Markdown link ([text](../path.md)) follows the file instead: when the
    /// path changes inside the domain, links to it and its own relative links
    /// are rewritten so they land on the same files. Defaults to true; false
    /// leaves them dangling.
    #[serde(default)]
    pub update_links: Option<bool>,
}

/// Parameters for `delete_engram`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeleteParams {
    /// A bare permalink, title or `crystalline://` URL. Without the scheme
    /// the identifier is domain-relative: never prefix it with a domain name.
    /// A file path is not an identifier: a miss names the permalink it
    /// probably meant.
    #[serde(alias = "permalink")]
    pub identifier: String,
    /// The engram's domain.
    pub domain: String,
    /// The checksum from a prior read. When supplied, the delete is refused as
    /// a conflict if the engram changed since that read. Omit for an
    /// unconditional delete (the MCP tool's existing behavior).
    #[serde(default)]
    pub expected_checksum: Option<String>,
}

/// Parameters for `search_engrams`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct SearchParams {
    /// The free-text query. Omit for a filter-only search.
    #[serde(default)]
    pub query: Option<String>,
    /// Restrict to these domains. Defaults to every registered domain.
    #[serde(default, deserialize_with = "null_as_default")]
    pub domains: Vec<String>,
    /// Filter by `type`.
    #[serde(rename = "type", default)]
    pub engram_type: Option<String>,
    /// Require all of these tags.
    #[serde(default, deserialize_with = "null_as_default")]
    pub tags: Vec<String>,
    /// Filter by `status`. `stable` and `current` mean the same state, so a
    /// filter on either word matches engrams carrying either; every other value
    /// matches exactly.
    #[serde(default)]
    pub status: Option<String>,
    /// Frontmatter filters, `{ key: value }` or `{ key: { $op: arg } }` with
    /// $eq, $in, $gt, $gte, $lt, $lte, $between `[lo, hi]`, $contains or
    /// $contains_any. $contains matches one element of a list exactly:
    /// `{ sources: { $contains: "https://example.com/a" } }`. $contains_any
    /// matches any of several:
    /// `{ sources: { $contains_any: ["https://example.com/a", "https://example.com/b"] } }`.
    /// A single value counts as a one-element list. $contains_any takes at
    /// most 100 distinct values. The filterable keys are the promoted ones
    /// (type, status, title, permalink,
    /// recorded_at, valid_from, valid_to, tags, plus timestamp for the write
    /// instant), every custom frontmatter key an engram carries (salience among
    /// them) and source_date, last_verified, stale_after, temporal_confidence,
    /// resource and verified. last_verified and stale_after carry the effective
    /// value whichever spelling an engram uses, so review_after is not a filter
    /// key of its own; the generated block's by actor is not filterable either.
    /// A status filter here matches exactly, so use the status parameter when
    /// you want the stable and current spellings folded together.
    #[serde(default)]
    pub metadata_filters: Option<serde_json::Value>,
    /// Only engrams recorded on or after this ISO date.
    #[serde(default)]
    pub after: Option<String>,
    /// hybrid (default), text, semantic, title or permalink. hybrid and semantic
    /// fall back to text when embeddings are unavailable.
    #[serde(default)]
    pub search_type: Option<String>,
    /// Minimum cosine similarity for a semantic hit.
    #[serde(default)]
    pub min_similarity: Option<f32>,
    /// Page size. Defaults to 10.
    #[serde(default)]
    pub limit: Option<usize>,
    /// One-based page number. Defaults to 1.
    #[serde(default)]
    pub page: Option<usize>,
}

/// Parameters for `build_context`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContextParams {
    /// A `crystalline://domain/permalink` anchor. A `/*` suffix globs a prefix.
    pub anchor: String,
    /// Traversal depth, 1 to 3. Defaults to 1.
    #[serde(default)]
    #[schemars(range(min = 1, max = 3))]
    pub depth: Option<u8>,
    /// Restrict the returned neighborhood to these domains.
    #[serde(default, deserialize_with = "null_as_default")]
    pub domains: Vec<String>,
    /// A recency window such as `7d`, `24h`, `2w` or `1y`: only related engrams
    /// recorded inside it come back (one with no `recorded_at` does not). The
    /// anchors always come back. Ranking still runs over the whole
    /// neighbourhood, so an older engram still links a recent one in.
    #[serde(default)]
    pub timeframe: Option<String>,
    /// Maximum related engrams beyond the anchors, keeping the top-ranked. Defaults to 10, at most 100.
    #[serde(default)]
    #[schemars(range(max = 100))]
    pub max_related: Option<usize>,
}

/// Parameters for `recent_activity`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RecentParams {
    /// Restrict to these domains. Defaults to every registered domain.
    #[serde(default, deserialize_with = "null_as_default")]
    pub domains: Vec<String>,
    /// A recency window such as `7d`, `24h` or `2w`. Defaults to `7d`.
    #[serde(default)]
    pub timeframe: Option<String>,
    /// Restrict to these `type` values.
    #[serde(default, deserialize_with = "null_as_default")]
    pub types: Vec<String>,
}

/// Parameters for `list_domains`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ListDomainsParams {
    /// Include each domain's MANIFEST `When to Use` routing bullets.
    #[serde(default)]
    pub include_routing: bool,
}

/// Parameters for `browse_domain`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct BrowseParams {
    /// The domain to browse.
    pub domain: String,
    /// A domain-relative folder path. Defaults to the root.
    #[serde(default)]
    pub path: Option<String>,
    /// How many folder levels deep to list. Defaults to 1.
    #[serde(default)]
    pub depth: Option<usize>,
    /// An optional glob to filter engram paths.
    #[serde(default)]
    pub glob: Option<String>,
}

/// Parameters for `validate_engrams`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ValidateParams {
    /// The domain whose engrams to validate against its schema engrams.
    pub domain: String,
    /// Validate only this engram.
    #[serde(default)]
    pub identifier: Option<String>,
    /// Validate only engrams of this `type`.
    #[serde(rename = "type", default)]
    pub engram_type: Option<String>,
    /// Also report schema drift: observation categories and relation types
    /// in use but undeclared by the schema, and declared but unused.
    #[serde(default)]
    pub drift: bool,
}

/// Parameters for `infer_schema`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InferParams {
    /// The domain to infer a schema from.
    pub domain: String,
    /// The `type` whose engrams to generalize into a schema.
    #[serde(rename = "type")]
    pub engram_type: String,
    /// Frequency at or above which a field is suggested. Defaults to 0.25.
    #[serde(default)]
    pub threshold: Option<f64>,
}

/// Parameters for `vocabulary`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct VocabularyParams {
    /// Restrict to one domain. Omit for a vocabulary across every domain.
    #[serde(default)]
    pub domain: Option<String>,
}

/// Parameters for `evolve_engrams`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct EvolveParams {
    /// Restrict the sweep to these domains. Omit to sweep every registered
    /// domain.
    #[serde(default, deserialize_with = "null_as_default")]
    pub domains: Vec<String>,
    /// Restrict the sweep to these detector families: temporal (validity
    /// windows, staleness and the supersede lifecycle), structure (references,
    /// reciprocity, orphans, stubs and size), redundancy (duplicate content,
    /// colliding titles and tag drift) or meaning (semantic twins and possible
    /// contradictions). Omit for all four.
    #[serde(default, deserialize_with = "null_as_default")]
    pub families: Vec<String>,
    /// Restrict the sweep to these rule ids, for example V001 or V201. Omit for
    /// every rule in the requested families.
    #[serde(default, deserialize_with = "null_as_default")]
    pub rules: Vec<String>,
    /// Drop findings scoring under this priority, 0 to 100. Useful to see only
    /// what matters most on a large archive.
    #[serde(default)]
    pub min_priority: Option<u8>,
    /// Keep one class of finding: mechanical (completes intent the archive
    /// already records, safe to fix without asking) or judgment (changes what
    /// the archive claims, left for a person). A headless run passes
    /// mechanical. Omit for both.
    #[serde(default)]
    pub class: Option<String>,
    /// Page size. Defaults to 10, capped at 100.
    #[serde(default)]
    pub limit: Option<usize>,
    /// One-based page number. Defaults to 1.
    #[serde(default)]
    pub page: Option<usize>,
    /// Evaluate the temporal rules as of this ISO date (YYYY-MM-DD) instead of
    /// today, so a run is reproducible. Only the date comparisons move; nothing
    /// else about the sweep changes.
    #[serde(default)]
    pub today: Option<String>,
    /// Include the findings acknowledgments suppressed, each marked
    /// acknowledged with the scope and note that silenced it. Off by default:
    /// the queue is what still needs deciding, and this is the audit view of
    /// what was already decided.
    #[serde(default)]
    pub include_acknowledged: bool,
}

/// Parameters for `read_reflection`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ReadReflectionParams {
    /// The domain whose Reflection to read.
    pub domain: String,
    /// A reflection's path inside reflections/, for example guides/deploying.md
    /// or PACT.md. Omit for the tree of every reflection with titles and open
    /// thread counts. A file's path inside reflections/ (assets/flow.png)
    /// returns that file itself: its mime, size and sha256 with `text` for a
    /// text file, an image block for a picture (see include_images) and
    /// `base64` otherwise.
    #[serde(default)]
    pub path: Option<String>,
    /// Words to search the Reflection for, instead of reading one page or the
    /// tree: the answer is the matching sections, best first, each with its
    /// page, title, section id, heading and a snippet. Leave out path.
    #[serde(default)]
    pub query: Option<String>,
    /// With query: hybrid (default), text or semantic. hybrid and semantic
    /// answer as text until the pages are embedded.
    #[serde(default)]
    pub search_type: Option<String>,
    /// With query: hits per page, default 10, at most 100.
    #[serde(default)]
    pub limit: Option<usize>,
    /// With query: one-based page, default 1.
    #[serde(default)]
    pub page: Option<usize>,
    /// For a file path under assets/: how a picture (png, jpeg, gif, webp up
    /// to 5 MiB) comes back. Left out or true, as an image block you can look
    /// at, with no base64; false, as base64 in the JSON with no image block.
    /// Pass false to copy a picture: write_asset takes that base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_images: Option<bool>,
}

/// Parameters for `write_reflection`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct WriteReflectionParams {
    /// The domain whose Reflection to change.
    pub domain: String,
    /// write (the default: create or replace a reflection or PACT.md, or
    /// change one section of it with operation), move, delete, settle (mark
    /// people's changes to sections as taken in or kept), retire (take a
    /// page out of the navigation, kept and restorable; an unattended
    /// session retires and never deletes), restore (bring a retired page
    /// back), reconciled (record that a page was brought in line with its
    /// pacts, with outcome updated or unchanged), mark_stale (mark a page
    /// not fresh: the next reflect run reconciles it and the pages it owns,
    /// without the shortcut; edit access), write_asset
    /// (upload a file under reflections/assets/: path, and content or
    /// base64; replacing one with overwrite needs curate access), move_asset
    /// or delete_asset (move or remove a file under reflections/assets/; both
    /// need curate access), dismiss (an unreflected folder whose engrams need
    /// no page, for example one the pact gives no page on purpose: pass the
    /// item's folder and version; the queue leaves it out until the folder's
    /// engrams change; curate access) or undismiss (take a dismissed folder
    /// back: folder).
    #[serde(default)]
    pub action: Option<String>,
    /// The reflection's path inside reflections/, ending in .md; for
    /// write_asset, move_asset and delete_asset the file's path inside
    /// reflections/, for example assets/flow.png. Every action but dismiss
    /// and undismiss needs it.
    #[serde(default)]
    pub path: String,
    /// write: the whole markdown of the reflection. Keep the <!-- r:... -->
    /// id lines a read returned as they are; Crystalline gives a new ##
    /// heading its id line, never write one yourself. The reflection:
    /// frontmatter key is Crystalline's bookkeeping; never write it (pass
    /// sources instead). Leave it out when you pass operation, and when you
    /// pass sources alone to curate sections as the page stands.
    #[serde(default)]
    pub markdown: Option<String>,
    /// write: change one section instead of the whole page, the way
    /// edit_engram does: replace_section, insert_before_section or
    /// insert_after_section, with section and content. The section's id line
    /// stays where it is.
    #[serde(default)]
    pub operation: Option<String>,
    /// write with operation: the section's heading path, for example
    /// `## Night deploys` (or `## API > ### Auth`).
    #[serde(default)]
    pub section: Option<String>,
    /// write with operation: the section body (never repeat the heading; a
    /// repeat is dropped), or for insert_before_section the text to put above
    /// the heading. write_asset: the file's text, for a text file (svg, txt,
    /// csv, json, yaml, toml, xml).
    #[serde(default)]
    pub content: Option<String>,
    /// write_asset: the file's bytes, base64 encoded (standard alphabet), at
    /// most 10 MiB. Pass exactly one of content or base64.
    #[serde(default)]
    pub base64: Option<String>,
    /// write_asset: replace a file already at path (needs curate access).
    /// Without it a file there is refused and nothing is written.
    #[serde(default)]
    pub overwrite: bool,
    /// write with replace_section: replace deeper subsections too.
    #[serde(default)]
    pub include_subsections: bool,
    /// write: the engrams each section was built from, by a `##` section's
    /// id or heading text (a heading this write creates included): a
    /// permalink for an engram in this domain, a
    /// `crystalline://<domain>/<permalink>` address for one in another
    /// domain you can read. Naming a section here curates it: it records
    /// what the section reflects (an agent's own text is reflected with or
    /// without sources). Without markdown and
    /// operation, sources curate the sections as the page stands: none of
    /// its text is rewritten, though a heading without an id line still gets
    /// one and addresses are spelled with current domain names.
    #[serde(default, deserialize_with = "null_as_default")]
    pub sources: BTreeMap<String, Vec<String>>,
    /// move: the new path inside reflections/; move_asset: the file's new
    /// path inside reflections/, assets/...
    #[serde(default)]
    pub to: Option<String>,
    /// settle: the section ids whose change you settle; leave it out to
    /// settle the whole page, its top included. A heading with no id line
    /// yet is left out: it gets one on the next write, then settle again.
    #[serde(default, deserialize_with = "null_as_default")]
    pub sections: Vec<String>,
    /// settle: kept (the person's text stands and the sources stay) or
    /// taken_in (you changed the engrams to match; their checksums are
    /// refreshed). reconciled: updated (the page changed) or unchanged.
    #[serde(default)]
    pub outcome: Option<String>,
    /// write, on create only: the page that owns the new page, by its path
    /// inside reflections/. Reconciling the owner keeps its owned pages
    /// current. restore: the page the retired page was owned by, to put it
    /// back under that page; leave it out to restore it as a page of its own.
    #[serde(default)]
    pub owner: Option<String>,
    /// reconciled: the version of the stale item the reconcile settled, as
    /// the item gave it. Needed while the page is stale; a version from
    /// before the page's last reconcile is refused as an older period.
    /// dismiss: the unreflected item's version; a version that is not the
    /// item's current one is refused (read the queue again).
    #[serde(default)]
    pub version: Option<String>,
    /// dismiss and undismiss: the unreflected item's folder, as the item
    /// gave it (empty for engrams at the domain's root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// mark_stale: mark only this page, not the pages it owns.
    #[serde(default)]
    pub only_page: bool,
    /// write: the checksum read_reflection returned; a reflection that changed
    /// since is refused rather than overwritten.
    #[serde(default)]
    pub expected_checksum: Option<String>,
    /// Only create: refuse when a reflection already lives at `path`. Set by
    /// the REST `PUT` with `"create": true`; never deserialized, so
    /// the MCP schema does not show it (schemars honours `serde(skip)`).
    #[serde(skip)]
    pub create_only: bool,
    /// A person confirmed this write: its sections may carry text from a
    /// domain fewer people may read than the page's, or one not shared
    /// through GitHub while the page is backed up there. Holds the `basis`
    /// of the question they said yes to
    /// (`Engine::reflection_disclosure_question`), so a write whose readers
    /// changed since is refused rather than recorded for readers the person
    /// never saw. Set only by the surface that asked that person (the MCP
    /// server after its question was answered); never deserialized, so no
    /// agent can set it in its arguments and the MCP schema does not show it.
    #[serde(skip)]
    pub disclosed: Option<String>,
}

/// Which pages a not-fresh mark names ([`MarkStale`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkPages {
    /// One page, by its path inside reflections/.
    One(String),
    /// Several pages, in the order given.
    Many(Vec<String>),
    /// Every page of the Reflection that is not retired.
    All,
}

/// A request to mark Reflection pages not fresh
/// (`Engine::mark_reflection_stale`): the next reflect run reconciles them
/// in full, without the "changed_engrams 0" shortcut.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkStale {
    /// The pages to mark.
    pub pages: MarkPages,
    /// Mark only the named pages, not the pages they own. Without it the
    /// pages each named page owns are marked too, recursively.
    #[serde(default)]
    pub only_page: bool,
}

/// A change to a Reflection page's settings, the frontmatter keys only a
/// curator changes (`PATCH /domains/{domain}/reflection/settings`): each
/// key left out keeps its value, an empty value takes the key off the page,
/// and any other value sets it. The page's text is not touched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageSettingsChange {
    /// The page's path inside reflections/.
    pub path: String,
    /// How often the page is brought in line with its pacts: 1h, 6h, 1d,
    /// 7d, 30d or any span of an hour or more.
    #[serde(default)]
    pub freshness: Option<String>,
    /// The page of this Reflection whose pact this page follows.
    #[serde(default)]
    pub follows: Option<String>,
    /// The page's status; a retired word is refused (retire the page
    /// instead).
    #[serde(default)]
    pub status: Option<String>,
}

/// Arguments of the remote `engram_facts` tool: the engrams of `domain` a
/// connected machine asks the facts of, by permalink and by folder glob.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct FactsParams {
    /// The domain, in any spelling the caller knows it by.
    pub domain: String,
    /// Permalinks of cited engrams.
    #[serde(default)]
    pub permalinks: Vec<String>,
    /// Folder globs of covered engrams (`*` stays in one folder, `**` crosses).
    #[serde(default)]
    pub folders: Vec<String>,
}

/// Parameters for `discuss`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct DiscussParams {
    /// The domain whose Reflection holds the reflection.
    pub domain: String,
    /// open (the default), answer, resolve, reopen or list.
    #[serde(default)]
    pub action: Option<String>,
    /// The reflection's path inside reflections/. For list, omit it to list
    /// the threads of every reflection.
    #[serde(default)]
    pub path: Option<String>,
    /// open: the section the thread is about, by id or heading. Omit it (or
    /// pass `_page`) to open a thread on the whole page, with no quote.
    #[serde(default)]
    pub section: Option<String>,
    /// open: the exact passage the thread is about, quoted from the section.
    /// Omit to discuss the whole section. A thread on the whole page takes
    /// none.
    #[serde(default)]
    pub quote: Option<String>,
    /// open: which occurrence of the quote in the section, counting from 1.
    #[serde(default)]
    pub occurrence: Option<u32>,
    /// answer, resolve, reopen: the thread id (t-...).
    #[serde(default)]
    pub thread: Option<String>,
    /// What you say. For resolve it is the short outcome where there is
    /// one, and it may be left out. Write it in plain words for people: no
    /// engram links.
    #[serde(default)]
    pub text: Option<String>,
    /// open: this thread answers a person's change to the section (a feedback
    /// item from reflect) instead of settling it; the feedback item waits while
    /// the thread is open. Needs curate access and a section: a thread on the
    /// whole page answers no feedback.
    #[serde(default)]
    pub answers_feedback: bool,
    /// list: open (the default), resolved or all.
    #[serde(default)]
    pub status: Option<String>,
}

/// Parameters for `reflect`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ReflectParams {
    /// The domains whose Reflection queue to return. Omit for every domain
    /// with a Reflection you can work on here.
    #[serde(default, deserialize_with = "null_as_default")]
    pub domains: Vec<String>,
    /// Restrict to these kinds: feedback (what people changed), update (what
    /// changed in the engrams, or what the Reflection does not cover yet),
    /// review (threads waiting for you). Omit for all three.
    #[serde(default, deserialize_with = "null_as_default")]
    pub kinds: Vec<String>,
    /// Page size. Defaults to 10, capped at 100.
    #[serde(default)]
    pub limit: Option<usize>,
    /// One-based page number. Defaults to 1.
    #[serde(default)]
    pub page: Option<usize>,
    /// Whether to hand out `stale` items: pages whose freshness ran out or
    /// that a person marked not fresh, and that a reconcile brings in line
    /// with their pacts again. Omit for the
    /// default: a run (an unattended session or one holding a loop's
    /// lease) gets them, an interactive session does not. A stale item's
    /// `changed_engrams` counts the engrams changed since its last
    /// reconcile in the domains you may read, or is null when that is
    /// unknown (a domain on a connected server, or a file domain that could
    /// not be walked). A count of 0 lets a page be recorded unchanged at
    /// once, never a marked one (`refresh_requested` or `owned_marked`).
    // Left out when unset, so a call forwarded to an older server, which
    // refuses a key it does not know, carries it only when it was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
    /// Screen the named `domains` the way an unnamed queue screens every
    /// domain: one that is read-only, replaced by a connected server, not
    /// registered, or not in effect, or that the caller cannot work, is
    /// left out instead of refused, and one whose state cannot be read is
    /// named in `scope.unreadable` (one whose Reflection is pending in
    /// `scope.pending`). Every domain is still checked with the
    /// caller's own rights; the flag only turns a per-domain refusal into a
    /// skip. Any caller may send it; a connected machine sends it to ask a
    /// server for exactly the domains it mounts from it, so the server's
    /// counts and pages cover the rows shown there. Kept out of the MCP
    /// schema.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(skip)]
    pub skip_unavailable: bool,
}

/// Parameters for `configure`. Omit everything to see the current settings,
/// and with `github.enabled` on the GitHub connection too; with it off the
/// snapshot reports that the feature is off and how to turn it on, leaving
/// the stored credential unread. `token` or `connect` handle a GitHub
/// connect action on their own and ignore `set`/`unset` in the same call;
/// give them on a separate call from a settings change. With `domain`, every
/// key in `set` and `unset` is that domain's; instance settings go in a call
/// without it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ConfigureParams {
    /// A domain to see and change instead of the instance. configure then
    /// answers how that domain behaves: its MANIFEST policy keys (sharing:
    /// proposal or direct; generated_indexes: local or shared; domain_name:
    /// the name links use; read_only: off or on; reflection: off or on;
    /// reflect_trigger and evolve_trigger: off or webhook, to have the
    /// instance send a signed webhook when reflect or evolve work is due;
    /// reflection_home is filled in when Reflection is switched on, never
    /// set; team marks a domain shared through GitHub and is added by the
    /// next share from a connected instance, never set; evolve_home names
    /// the one instance whose scheduled evolve runs work a team domain, is
    /// filled in by the first scheduled evolve run there and never set, and
    /// unset moves it; provisioning: ask or allow, where allow gives people
    /// who made no provisioning decision everything the domain ships, its
    /// commands, agents and MCP servers included), what each MANIFEST section does and its .crystalline.yaml rule
    /// overrides. set and unset then address that
    /// domain: a policy key, `rules.<rule id>` (a verify rule's severity) or
    /// token_budget. Omit it for the instance settings.
    #[serde(default)]
    pub domain: Option<String>,
    /// Settings to change, key to value, for example { "github.enabled":
    /// "true" }. Values are strings; a number or a boolean is read as its
    /// string form. Applied in ascending key order; the first invalid key or
    /// value stops the rest and reports what was already applied. Omit or
    /// pass an empty object to leave settings unchanged.
    #[serde(default, deserialize_with = "scalar_strings")]
    pub set: BTreeMap<String, String>,
    /// Setting keys to reset to their default, applied after `set`. Omit or
    /// pass an empty array to leave settings unchanged.
    #[serde(default, deserialize_with = "null_as_default")]
    pub unset: Vec<String>,
    /// Pass "github" to link a GitHub account: starts a short code to
    /// confirm at github.com/login/device, then click Authorize on the page
    /// that follows; the result carries next_steps to relay verbatim, and
    /// calling configure again reports whether the sign-in landed. Omit
    /// when `token` is supplied. Works whether or not github.enabled is on
    /// yet; enabling is only needed for team domains.
    #[serde(default)]
    pub connect: Option<String>,
    /// A GitHub personal access token, connecting immediately instead of the
    /// short-code flow.
    #[serde(default)]
    pub token: Option<String>,
    /// A GitHub Enterprise Server host for this connect only, for example
    /// github.example.com. It is never saved; a lasting GitHub Enterprise
    /// Server setup is the operator's, with the crystalline CLI.
    #[serde(default)]
    pub host: Option<String>,
    /// With connect: github, abandon a pending sign-in and start a fresh
    /// code.
    #[serde(default)]
    pub restart: bool,
    /// A connected server by the name `crystalline connect` gave it (for
    /// example pi): see and change that server's instance settings instead
    /// of this machine's, or with connect: github link your own GitHub
    /// account there, under the connected account's rights on that server.
    /// Only a local session on this machine reaches a connected server.
    /// Omit it for this machine. A call that names a domain already goes
    /// where that domain lives; when the name stands for a connected
    /// server's domain and this machine's own domain it hides, `local` picks
    /// this machine's copy and the server's name picks the server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// Parameters for `add_domain`. The mode follows the parameters: `repo` makes
/// it a GitHub team domain, `virtual: true` a database-backed domain, and
/// otherwise it is a local folder domain. `repo` and `virtual` are mutually
/// exclusive.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AddDomainParams {
    /// The domain name. Optional for a team domain (defaults to the
    /// repository's own name) and for a local domain given a `folder` (defaults
    /// to the folder's name); required for a virtual domain.
    #[serde(default)]
    pub domain: Option<String>,
    /// A local folder domain, engrams as markdown files on disk. Where the
    /// domain lives on this machine; created and given a starter `MANIFEST.md`
    /// when empty, adopted in place when it already holds engrams. Defaults to
    /// the configured domains root at `<root>/<domain>` (root default
    /// `~/.crystalline`). The default mode when neither `repo` nor
    /// `virtual` is given.
    #[serde(default)]
    pub folder: Option<String>,
    /// A database-backed virtual domain with no files on disk. Requires
    /// `domain`; cannot be combined with `repo` or `folder`.
    #[serde(rename = "virtual", default)]
    pub is_virtual: bool,
    /// A GitHub team domain: the repository, `owner/name`. Registers the
    /// repository as a local domain and downloads its knowledge to share back.
    /// Requires GitHub collaboration to be enabled first (configure
    /// github.enabled). Cannot be combined with `virtual`.
    #[serde(default)]
    pub repo: Option<String>,
    /// A subfolder within `repo` that is the domain root, for a team domain
    /// living inside a bigger repository. Defaults to the repository root.
    #[serde(default)]
    pub path: Option<String>,
    /// The branch to track, for a team domain. Defaults to the repository's
    /// default branch, asked from GitHub when the domain is added.
    #[serde(default)]
    pub branch: Option<String>,
    /// Who may read a team domain: `shared` (everyone signed in) or
    /// `private` (only people with access on GitHub). Required with `repo`
    /// on an instance with a GitHub App, because access there follows GitHub
    /// and nobody should open a confidential repository by accident; ignored
    /// with a note without an App. Only with `repo`.
    #[serde(default)]
    pub readers: Option<Readers>,
    /// A connected server by the name `crystalline connect` gave it (for
    /// example pi): create the virtual or team domain there instead of on
    /// this machine, under the connected account's rights on that server,
    /// and mount it here right away. A folder domain lives on this
    /// machine's disk and never takes it. Only a local session on this
    /// machine reaches a connected server. Omit it for this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// Who may read a domain connected to GitHub on an instance with a GitHub
/// App, chosen when it is connected. Access to such a domain follows GitHub:
/// `shared` lets everyone signed in read it, `private` only the people with
/// access to the repository on GitHub. Without an App it is not asked and
/// is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Readers {
    /// Everyone signed in reads it.
    Shared,
    /// Only people with access to the repository on GitHub read it.
    Private,
}

impl Readers {
    /// The spelling every surface takes and reports: `shared` or `private`.
    pub fn as_str(self) -> &'static str {
        match self {
            Readers::Shared => "shared",
            Readers::Private => "private",
        }
    }

    /// Reads `shared` or `private`, ignoring case and surrounding space.
    pub fn parse(value: &str) -> Option<Readers> {
        match value.trim().to_ascii_lowercase().as_str() {
            "shared" => Some(Readers::Shared),
            "private" => Some(Readers::Private),
            _ => None,
        }
    }
}

/// Parameters for `remove_domain`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct RemoveDomainParams {
    /// The registered domain to unregister.
    pub domain: String,
    /// Required to unregister a VIRTUAL domain, whose engrams live in the
    /// database and are deleted with it. Ignored for a file domain, whose
    /// files are never touched either way.
    #[serde(default)]
    pub purge: bool,
    /// Every OTHER actor holding private drafts in this domain, by name.
    /// Required when anybody but you is drafting here: a removal ends their
    /// unshared work and nothing brings it back, so it is named rather than
    /// assumed. The refusal says who, and how many drafts each of them holds.
    /// Your own drafts need no naming, and naming yourself as well is taken
    /// and changes nothing - so the actor list a removal preview or a
    /// refusal reports can be sent back as it stands.
    #[serde(default)]
    pub end_drafts: Vec<String>,
    /// Which place the name means, when this machine's own domain and a
    /// connected server's domain have it: `local` for this machine's copy,
    /// or the server's name (as `crystalline connect` gave it). Leave it out
    /// otherwise; an ambiguous name without it asks which one is meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// Parameters for `share_changes`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ShareChangesParams {
    /// The domain whose new knowledge to share.
    pub domain: String,
    /// A title for the shared proposal. Defaults to a generated summary.
    #[serde(default)]
    pub title: Option<String>,
    /// A longer description of what changed and why.
    #[serde(default)]
    pub description: Option<String>,
    /// Amend this open proposal (layer) instead of stacking a new one - the
    /// way to answer its review feedback.
    #[serde(default)]
    pub proposal: Option<u64>,
    /// Share only these changed files (domain-relative); omitted shares every
    /// unshared change. Folder indexes of the affected folders ride along.
    #[serde(default)]
    pub files: Option<Vec<String>>,
    /// On a domain whose MANIFEST says sharing: direct: true shares the same
    /// changes as a proposal instead of a commit on the branch, false tries
    /// the direct commit only and never falls back. Omit it to let the share
    /// decide: after the branch refused your direct commit once, a share
    /// tries the commit again and opens a proposal when it is refused. A
    /// domain that opens proposals ignores it.
    #[serde(default)]
    pub as_proposal: Option<bool>,
}

/// Parameters for `discard_changes`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DiscardChangesParams {
    /// The team domain the changes belong to.
    pub domain: String,
    /// The domain-relative paths to put back the way the team has them.
    pub paths: Vec<String>,
    /// Optional guard, path to the SHA-256 hex of the current content you
    /// looked at (the `sha` origin_status reports with diff: true). A path
    /// whose content moved since is refused as changed_since. Omit it to
    /// discard each named path unconditionally.
    #[serde(default)]
    pub expected: Option<std::collections::BTreeMap<String, String>>,
}

/// Parameters for `update_domain`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct UpdateDomainParams {
    /// The domain to bring up to date. Omit to update every shared domain.
    #[serde(default)]
    pub domain: Option<String>,
}

/// Parameters for `origin_status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct OriginStatusParams {
    /// Restrict the review to this domain. Omit to review every shared
    /// domain.
    #[serde(default)]
    pub domain: Option<String>,
    /// Name the unshared files instead of only counting them: each domain
    /// then carries a detail block listing the changed paths grouped as
    /// added, modified and deleted, plus how many generated folder listings
    /// ride along. Ask for it whenever you have to say WHAT is unshared;
    /// leave it off when the count is all you need.
    #[serde(default)]
    pub detail: bool,
    /// With detail, also return both sides of every unshared file: the
    /// team's copy and yours, so you can say what changed before sharing or
    /// discarding. Requires domain, and implies detail.
    #[serde(default)]
    pub diff: bool,
}

/// Parameters for `resolve_conflict`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ResolveConflictParams {
    /// The domain the conflict belongs to.
    pub domain: String,
    /// The domain-relative path of the flagged engram.
    pub path: String,
    /// One of mine (keep your version), theirs (take the team's version) or
    /// merged (use `content`). Pass it on every call: a call without it is
    /// refused with text that names the three values.
    #[serde(default)]
    pub resolution: Option<String>,
    /// The merged markdown content. Required when `resolution` is merged.
    #[serde(default)]
    pub content: Option<String>,
    /// For your own draft conflict: the `upstream_sha256` that
    /// origin_status with detail gave for it when you read the team's side.
    /// If the team changed that side since, the call is refused and nothing
    /// changes, so you never settle against team text you did not read;
    /// read origin_status with detail again and decide on the new text.
    /// Omit it and nothing is checked.
    #[serde(default)]
    pub expected_upstream_sha256: Option<String>,
}

/// Parameters for `withdraw_proposal`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WithdrawProposalParams {
    /// The team domain the proposal belongs to.
    pub domain: String,
    /// The proposal number. Omit to withdraw the domain's single open
    /// proposal.
    #[serde(default)]
    pub proposal: Option<u64>,
    /// Also restore the shared files to their pre-share content (files
    /// edited since sharing are left alone). Default false: the knowledge
    /// stays local, only the proposal goes away.
    #[serde(default)]
    pub revert: Option<bool>,
}

/// Parameters for `skills`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SkillsParams {
    /// The skill to read: its name, or `<domain>/<name>` when two skills
    /// share the name (a built-in keeps its bare name). Omit for the index
    /// of every skill this server serves you.
    #[serde(default)]
    pub name: Option<String>,
    /// One file of that skill, by its path inside the skill (for example
    /// `scripts/check.sh`). Needs name.
    #[serde(default)]
    pub file: Option<String>,
}

/// Parameters for `provision`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProvisionParams {
    /// What to do: "status" reports decisions, every artifact a domain ships
    /// with whether it is installed, and installed state; "allow" or "deny"
    /// records an all or nothing decision for `domain` and applies it; "take"
    /// or "skip" installs or leaves out single artifacts of `domain` and
    /// applies it; "apply" reconciles current decisions. A decision "default"
    /// in status means the domain's MANIFEST allows what it ships for a person
    /// who made no decision.
    pub action: String,
    /// The domain for allow, deny, take or skip. Omit for status and apply.
    #[serde(default)]
    pub domain: Option<String>,
    /// The artifacts for take or skip, as `<kind>/<name>` exactly as status
    /// lists them, for example "skills/tide-tables" or "mcps/lighthouse".
    #[serde(default)]
    pub artifacts: Vec<String>,
}

/// A params struct that names existing domains, so a caller may spell each
/// one as its local name, its canonical name or an alias.
///
/// Only references to domains that already exist implement this. A name a
/// registration introduces (`add_domain`'s `domain`, a rename's new name) is
/// not a reference: mapping it through the table would let a new domain adopt
/// or collide with the domain an alias already points at, so those params keep
/// what the caller typed.
pub trait DomainArgs {
    /// Map every domain spelling this value carries to a local name.
    fn localize_domains(&mut self, local: &dyn Fn(&str) -> String);
}

/// A `crystalline://` identifier with its domain segment localized; any other
/// text unchanged, the permalink, a fragment and a glob byte for byte.
pub fn localize_identifier(identifier: &str, local: &dyn Fn(&str) -> String) -> String {
    let Some(rest) = identifier.strip_prefix(crystalline_core::address::SCHEME) else {
        return identifier.to_string();
    };
    let (domain, tail) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    if domain.is_empty() {
        return identifier.to_string();
    }
    format!(
        "{}{}{tail}",
        crystalline_core::address::SCHEME,
        local(domain)
    )
}

fn localize_one(value: &mut String, local: &dyn Fn(&str) -> String) {
    *value = local(value);
}

fn localize_opt(value: &mut Option<String>, local: &dyn Fn(&str) -> String) {
    if let Some(value) = value {
        localize_one(value, local);
    }
}

fn localize_all(values: &mut [String], local: &dyn Fn(&str) -> String) {
    for value in values {
        localize_one(value, local);
    }
}

fn localize_id(identifier: &mut String, local: &dyn Fn(&str) -> String) {
    *identifier = localize_identifier(identifier, local);
}

/// `DomainArgs` for a params struct, naming which fields hold a domain name
/// (`one`, `opt`, `all`) and which hold an identifier (`id`, `id_opt`).
macro_rules! domain_args {
    ($ty:ty { $($kind:ident $field:ident),* $(,)? }) => {
        impl DomainArgs for $ty {
            fn localize_domains(&mut self, local: &dyn Fn(&str) -> String) {
                $(domain_args!(@field $kind, self.$field, local);)*
            }
        }
    };
    (@field one, $value:expr, $local:ident) => { localize_one(&mut $value, $local) };
    (@field opt, $value:expr, $local:ident) => { localize_opt(&mut $value, $local) };
    (@field all, $value:expr, $local:ident) => { localize_all(&mut $value, $local) };
    (@field id, $value:expr, $local:ident) => { localize_id(&mut $value, $local) };
    (@field id_opt, $value:expr, $local:ident) => {
        if let Some(identifier) = &mut $value {
            localize_id(identifier, $local);
        }
    };
}

domain_args!(WriteParams { one domain });
domain_args!(ReadParams { id identifier, opt domain });
domain_args!(EditParams { id identifier, one domain });
domain_args!(SaveParams { one domain, id identifier });
domain_args!(RetireParams { one domain, id identifier, id_opt successor });
domain_args!(SplitParams { one domain, id identifier });
domain_args!(MoveParams { id identifier, one domain, opt destination_domain });
domain_args!(DeleteParams { id identifier, one domain });
domain_args!(SearchParams { all domains });
domain_args!(ContextParams { id anchor, all domains });
domain_args!(RecentParams { all domains });
domain_args!(BrowseParams { one domain });
domain_args!(ValidateParams { one domain, id_opt identifier });
domain_args!(InferParams { one domain });
domain_args!(VocabularyParams { opt domain });
domain_args!(EvolveParams { all domains });
domain_args!(RemoveDomainParams { one domain });
domain_args!(ShareChangesParams { one domain });
domain_args!(DiscardChangesParams { one domain });
domain_args!(UpdateDomainParams { opt domain });
domain_args!(OriginStatusParams { opt domain });
domain_args!(ResolveConflictParams { one domain });
domain_args!(WithdrawProposalParams { one domain });
domain_args!(ProvisionParams { opt domain });
domain_args!(ConfigureParams { opt domain });
domain_args!(ReflectParams { all domains });
domain_args!(ReadReflectionParams { one domain });
domain_args!(WriteReflectionParams { one domain });
domain_args!(DiscussParams { one domain });
domain_args!(FactsParams { one domain });

// Every text a tool parameter carries may arrive with CRLF line endings, and is
// taken as the LF text it means: what Crystalline stores is LF only, and a
// find_text or a section heading sent with CRLF has to match that LF text. The
// conversion is `crystalline_core::to_lf`, applied once where each write verb
// takes its parameters.

fn lf(text: &mut String) {
    if let std::borrow::Cow::Owned(converted) = crystalline_core::to_lf(text) {
        *text = converted;
    }
}

fn lf_opt(text: &mut Option<String>) {
    if let Some(text) = text {
        lf(text);
    }
}

impl WriteParams {
    /// These parameters with every text in them as LF.
    pub(crate) fn lf_only(mut self) -> Self {
        lf_opt(&mut self.content);
        self
    }

    /// The engram body: `content`, or empty when it was left out (an
    /// engram write refuses that before it reads the body).
    pub fn body(&self) -> &str {
        self.content.as_deref().unwrap_or_default()
    }
}

impl EditParams {
    /// These parameters with every text in them as LF.
    pub(crate) fn lf_only(mut self) -> Self {
        lf_opt(&mut self.content);
        lf_opt(&mut self.value);
        lf_opt(&mut self.section);
        lf_opt(&mut self.find_text);
        if let Some(values) = &mut self.values {
            values.iter_mut().for_each(lf);
        }
        self
    }
}

impl SaveParams {
    /// These parameters with the document as LF.
    pub(crate) fn lf_only(mut self) -> Self {
        lf(&mut self.content);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The `domain` parameter of `configure` is what an agent reads to learn
    /// which policy keys it may set. Every `policy_registry` key must be named
    /// there, so a key that joins the registry cannot go unannounced.
    #[test]
    fn configure_domain_description_names_every_policy_key() {
        let schema = serde_json::to_value(schemars::schema_for!(ConfigureParams)).unwrap();
        let description = schema["properties"]["domain"]["description"]
            .as_str()
            .expect("the domain parameter has a description");
        for spec in crystalline_core::policy_registry() {
            assert!(
                description.contains(spec.key),
                "configure's `domain` description does not name the policy key `{}`",
                spec.key
            );
        }
    }

    /// The list and map params switched to bare `Vec`/`BTreeMap` for a plain
    /// schema type must still accept an explicit `null` (which the CLI and some
    /// clients send for an empty list) and a missing key, both as empty, while
    /// a real value round-trips.
    #[test]
    fn list_and_map_params_tolerate_null_and_missing() {
        let s: SearchParams = serde_json::from_value(json!({
            "domains": null,
            "tags": null,
        }))
        .unwrap();
        assert!(s.domains.is_empty() && s.tags.is_empty());

        let c: ConfigureParams = serde_json::from_value(json!({
            "set": null,
            "unset": null,
        }))
        .unwrap();
        assert!(c.set.is_empty() && c.unset.is_empty());

        let missing: SearchParams = serde_json::from_value(json!({})).unwrap();
        assert!(missing.domains.is_empty() && missing.tags.is_empty());

        let real: SearchParams = serde_json::from_value(json!({
            "domains": ["a", "b"],
        }))
        .unwrap();
        assert_eq!(real.domains, vec!["a".to_string(), "b".to_string()]);
    }

    /// The table a test localizes through: `eng` and `old-eng` both mean
    /// `eng-knowledge`, anything else stays as typed.
    fn eng(spelling: &str) -> String {
        match spelling {
            "eng" | "old-eng" => "eng-knowledge".to_string(),
            other => other.to_string(),
        }
    }

    #[test]
    fn permalink_is_read_as_identifier_but_never_written() {
        let read: ReadParams =
            serde_json::from_value(json!({ "domain": "eng", "permalink": "runbook" })).unwrap();
        assert_eq!(read.identifier, "runbook");
        let value = serde_json::to_value(&read).unwrap();
        assert_eq!(value["identifier"], "runbook");
        assert!(value.get("permalink").is_none(), "{value}");
    }

    #[test]
    fn an_identifier_keeps_everything_but_its_domain_segment() {
        assert_eq!(
            localize_identifier("crystalline://eng/runbook#Steps", &eng),
            "crystalline://eng-knowledge/runbook#Steps"
        );
        assert_eq!(
            localize_identifier("crystalline://old-eng/ops/*", &eng),
            "crystalline://eng-knowledge/ops/*"
        );
        assert_eq!(
            localize_identifier("crystalline://eng", &eng),
            "crystalline://eng-knowledge"
        );
        // Unknown spellings, bare permalinks and an empty domain stay as typed.
        assert_eq!(
            localize_identifier("crystalline://nobody/x", &eng),
            "crystalline://nobody/x"
        );
        assert_eq!(localize_identifier("eng/runbook", &eng), "eng/runbook");
        assert_eq!(
            localize_identifier("crystalline:///x", &eng),
            "crystalline:///x"
        );
    }

    #[test]
    fn params_localize_every_domain_they_name() {
        let mut read = ReadParams {
            identifier: "crystalline://eng/runbook".to_string(),
            domain: Some("old-eng".to_string()),
            ..ReadParams::default()
        };
        read.localize_domains(&eng);
        assert_eq!(read.identifier, "crystalline://eng-knowledge/runbook");
        assert_eq!(read.domain.as_deref(), Some("eng-knowledge"));

        let mut search: SearchParams =
            serde_json::from_value(json!({ "domains": ["eng", "nobody"] })).unwrap();
        search.localize_domains(&eng);
        assert_eq!(search.domains, vec!["eng-knowledge", "nobody"]);

        let mut moved: MoveParams = serde_json::from_value(json!({
            "identifier": "runbook",
            "domain": "eng",
            "destination": "ops",
            "destination_domain": "old-eng",
        }))
        .unwrap();
        moved.localize_domains(&eng);
        assert_eq!(moved.domain, "eng-knowledge");
        assert_eq!(moved.destination_domain.as_deref(), Some("eng-knowledge"));
        // The destination is a folder, never a domain.
        assert_eq!(moved.destination, "ops");

        let mut context: ContextParams = serde_json::from_value(json!({
            "anchor": "crystalline://old-eng/ops/*",
            "domains": ["eng"],
        }))
        .unwrap();
        context.localize_domains(&eng);
        assert_eq!(context.anchor, "crystalline://eng-knowledge/ops/*");
        assert_eq!(context.domains, vec!["eng-knowledge"]);
    }

    /// The router forwards a call by serializing the params the MCP handler
    /// parsed; what it sends has to parse back to the same call.
    #[test]
    fn forwarded_params_serialize_back_to_what_they_parsed() {
        let raw = serde_json::json!({
            "identifier": "crystalline://jordi-acme/runbooks/deploy",
            "domain": "jordi-acme",
            "operation": "append",
            "content": "- [fact] x",
        });
        let parsed: EditParams = serde_json::from_value(raw.clone()).unwrap();
        let again: EditParams =
            serde_json::from_value(serde_json::to_value(&parsed).unwrap()).unwrap();
        assert_eq!(again.identifier, parsed.identifier);
        assert_eq!(again.domain, "jordi-acme");
        assert_eq!(again.content.as_deref(), Some("- [fact] x"));
        let search: SearchParams =
            serde_json::from_value(serde_json::json!({ "query": "q", "type": "decision" }))
                .unwrap();
        let back = serde_json::to_value(&search).unwrap();
        assert_eq!(
            back["type"], "decision",
            "renamed fields keep their wire name"
        );
        let read: ReadReflectionParams = serde_json::from_value(serde_json::json!({
            "domain": "eng",
            "query": "night",
            "search_type": "text",
            "limit": 5,
            "page": 2,
        }))
        .unwrap();
        let again: ReadReflectionParams =
            serde_json::from_value(serde_json::to_value(&read).unwrap()).unwrap();
        assert_eq!(again.query.as_deref(), Some("night"));
        assert_eq!(again.search_type.as_deref(), Some("text"));
        assert_eq!((again.limit, again.page), (Some(5), Some(2)));
        let write: WriteReflectionParams = serde_json::from_value(serde_json::json!({
            "domain": "jordi-acme",
            "path": "guides/a.md",
            "markdown": "# A\n",
            "sources": { "One": ["deploy"] },
        }))
        .unwrap();
        let sent = serde_json::to_value(&write).unwrap();
        assert!(
            sent.get("create_only").is_none(),
            "REST only, never forwarded: {sent}"
        );
        let again: WriteReflectionParams = serde_json::from_value(sent).unwrap();
        assert_eq!(again.sources, write.sources);
        assert_eq!(again.markdown.as_deref(), Some("# A\n"));
    }
}
