//! What a client sees before it sees any engram: which domains this instance
//! serves, what each one holds, and what each one is for.
//!
//! The listing and the tree pass the engine's own JSON through unchanged, so
//! the MCP tools and this API answer with one payload rather than two shapes
//! that drift. The manifest endpoint is the one wrapper here, because a
//! markdown document is not JSON: it is handed over as a string beside the
//! domain it belongs to.

use axum::Json;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, ETAG};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::auth::Identity;
use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, ConflictDetail, ProblemDetail, REVALIDATE, RestState,
    if_match, if_none_match_matches, precondition_failed, require_domain_read, versioned_etag,
};
use crate::engine::EngineError;
use crate::params::{BrowseParams, ListDomainsParams};
use crate::scope::Scope;
use crystalline_core::manifest_view::{
    ManifestFacts, ManifestProblemRow, PolicyRow, RoutingSection, manifest_facts,
};
use crystalline_core::provision::ArtifactListing;
use crystalline_core::{manifest_template, policy_registry, starter_stanzas};

/// `GET /domains` - every registered domain with its counts, its kind and its
/// routing bullets, plus the behavior rules that govern them.
///
/// `include_routing` is always on rather than a query parameter: a browser
/// client is exactly the caller that has no other way to learn what a domain is
/// for, and the bullets are a handful of lines per domain.
#[utoipa::path(
    get,
    path = "/api/v1/domains",
    tag = "domains",
    operation_id = "list_domains",
    responses(
        (
            status = 200,
            description = "The engine's own domain listing, unchanged.\n\nA \
                           domain that reviews changes before they land \
                           carries `review: \"overlay\"` and, for a caller \
                           with an account, `my_drafts`: how many draft \
                           changes of theirs are waiting to be shared. Both \
                           are absent on a domain that takes changes directly, \
                           and `my_drafts` is absent rather than zero when \
                           there is no account to count for - a client reads \
                           presence, since null and 0 are different facts.\n\n\
                           Every domain also carries `canonical_name` (the \
                           name its content carries), `aliases` (its former \
                           local names, still accepted as input), \
                           `name_origin` (`explicit` or `derived`, `null` for \
                           a legacy entry nothing has inferred yet), \
                           `shadowed` (whether another domain's local name \
                           already holds this one's canonical name - a bool, \
                           never naming the other domain), `renaming` \
                           (whether a rename has this domain paused right \
                           now; always present, so every row keeps the same \
                           columns) and `rename_pending` (`{from, to, \
                           seen_at}` when a sync saw this domain's MANIFEST \
                           `domain_name` change and nobody has finished the \
                           rename or kept the links yet, `null` \
                           otherwise).\n\n\
                           Every domain carries `may_share`: whether this \
                           session may drive the domain's share surfaces \
                           (its sync status, the preview, the share, a \
                           withdrawal and a conflict), answered by the gate \
                           those routes use. On a domain GitHub governs it \
                           follows the GitHub role, so it can be true for an \
                           instance viewer. A row's `read_only`, sent only \
                           when true, says this session cannot write into \
                           the domain; on a domain GitHub governs it follows \
                           the GitHub role too. `may_sync` says whether this \
                           session may start a sync of the domain by hand \
                           (an instance admin or a manager of the domain); \
                           a client shows the team sync card where either \
                           this or `may_share` is true. `history` says \
                           whether the history routes answer this session \
                           for an engram of the domain: true for a signed-in \
                           person where the domain is connected to GitHub \
                           and GitHub is switched on here. `engrams` \
                           counts every shared engram of the domain, the \
                           MANIFEST too; drafts are not in it. \
                           `has_manifest` says whether there is a MANIFEST \
                           in that number, so a client can take it off; \
                           it is left out when the index did not say.\n\n\
                           For an instance admin, `mounted` lists the \
                           domains this machine offers from connected \
                           servers (`crystalline connect`): each one's \
                           local `name`, its `source`, the server's \
                           `source_url`, its `remote_name` there and the \
                           `web_url` of its page on that server (`null` \
                           unless the address is http or https), built from \
                           the page address the server's last answer gave \
                           when one is kept, else from `source_url`. The \
                           listing reads only what this machine keeps and \
                           never asks a server. They are not served here.",
            body = Object,
            example = json!({
                "behavior": [
                    "Search before answering from memory.",
                    "Record what was learned as an engram."
                ],
                "domains": [{
                    "name": "eng",
                    "kind": "file",
                    "path": "/Users/ada/.crystalline/eng",
                    "engrams": 4,
                    "observations": 12,
                    "relations": 3,
                    "last_sync": "2026-08-05T09:14:22Z",
                    "private": false,
                    "canonical_name": "eng",
                    "aliases": [],
                    "name_origin": "derived",
                    "shadowed": false,
                    "renaming": false,
                    "rename_pending": null,
                    "may_share": false,
                    "may_sync": false,
                    "history": false,
                    "has_manifest": true,
                    "when_to_use": ["Route here for eng questions."]
                }]
            }),
        ),
        (
            status = 401,
            description = "No identity.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn list(
    State(state): State<RestState>,
    identity: Identity,
) -> Result<Json<Value>, ApiError> {
    let mut value = state
        .engine
        .list_domains(
            &ListDomainsParams {
                include_routing: true,
            },
            &identity.scope(),
        )
        .await?;
    if let Some(rows) = value.get_mut("domains").and_then(Value::as_array_mut) {
        let reader = super::reflections::caller(&identity);
        let with_manifest = state.engine.domains_with_manifest().await;
        for row in rows {
            if reads_only(&identity) {
                row["read_only"] = json!(true);
            }
            // The share routes' own gate, asked per domain, so a client
            // draws the share surfaces exactly where they are served.
            let may_share = match row.get("name").and_then(Value::as_str) {
                Some(name) => {
                    super::domains_admin::require_share_role_on(&state, &identity, name)
                        .await
                        .is_ok()
                        // What the share route asks next, so the row promises
                        // only what the route serves.
                        && crate::require_domain_write(&state, &identity, name)
                            .await
                            .is_ok()
                        // An archived repository takes no share at all.
                        && state.engine.github_archived_repo(name).is_none()
                }
                None => false,
            };
            row["may_share"] = json!(may_share);
            // Whether this session may start a sync of the domain by hand
            // (an instance admin or a manager of the domain): a client draws
            // the team sync card for it even where it may not share.
            let may_sync = match row.get("name").and_then(Value::as_str) {
                Some(name) => super::domains_admin::may_pull(&state, &identity, name).await,
                None => false,
            };
            row["may_sync"] = json!(may_sync);
            // The history routes' own decision, so a client offers a history
            // exactly where they answer with one.
            let history = row
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| state.engine.offers_history(name, &reader));
            row["history"] = json!(history);
            // Whether `engrams` has a MANIFEST in it. Left out where the index
            // gave no count or no answer: unknown is not "no".
            if let Some(names) = &with_manifest
                && row["engrams"].is_number()
            {
                let named = row["name"].as_str().is_some_and(|n| names.contains(n));
                row["has_manifest"] = json!(named);
            }
        }
    }
    // The servers this machine is connected to are its owner's business: an
    // instance admin sees their domains listed, nobody else does, so a team
    // server that happens to have sources never shows them to its members.
    if matches!(identity.scope(), Scope::User { admin: true, .. })
        && let Value::Object(map) = &mut value
    {
        map.insert("mounted".to_string(), state.engine.mounted_listing());
    }
    Ok(Json(value))
}

/// The anonymous viewer writes nothing over REST (`Identity::require_editor`
/// refuses it before any domain is asked), so a domain it reads is
/// read-only for it. The engine's open-tier carve-out is the MCP surface's
/// and does not hold here.
pub(crate) fn reads_only(identity: &Identity) -> bool {
    identity.anonymous
}

/// The query string `GET /domains/{domain}/tree` takes, mirroring
/// [`BrowseParams`] minus the domain the path already names.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TreeQuery {
    /// A domain-relative folder path. Defaults to the root.
    #[serde(default)]
    #[param(example = "notes")]
    path: Option<String>,
    /// How many folder levels deep to list. Defaults to 1. The `total` in the
    /// answer counts this depth, so it moves with this parameter and is not
    /// the folder's recursive size.
    #[serde(default)]
    #[param(example = 2)]
    depth: Option<usize>,
    /// A glob filtering the engram paths listed.
    #[serde(default)]
    #[param(example = "notes/**")]
    glob: Option<String>,
}

/// `GET /domains/{domain}/tree` - one domain's engrams and subfolders under a
/// path, the navigation a file tree in the UI is built from.
///
/// One level at a time and bounded: see [`crate::engine::TREE_LEVEL_CAP`] for
/// what a level that does not fit answers with.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/tree",
    tag = "domains",
    operation_id = "get_domain_tree",
    summary = "One level of a domain's folders and engrams.",
    description = "The navigation a file tree is built from, one level at a \
                   time and bounded: a level holding more engrams than the \
                   tree shows is cut, `total` says how many it really holds \
                   and `truncated` says the rows were cut, so a client can \
                   send its reader to the paged listing instead.\n\n`total` \
                   counts this level, not the folder: it moves with `depth` \
                   and leaves out everything nested deeper, so a folder of ten \
                   engrams holding a subfolder of a thousand reports ten here. \
                   `GET /domains/{domain}/engrams?path=...` counts the same \
                   folder recursively and reports the larger number. Neither \
                   is the other's approximation - a level states a fact about \
                   the rows it drew, a folder listing promises the folder. \
                   `folder_counts` carries that recursive number for each of \
                   `folders`, the reader's drafts included, so a tree can say \
                   \"N engrams in this folder\" without one listing per \
                   folder.\n\n`folders` \
                   is never cut, so a truncated level still names every folder \
                   a reader can descend into. A `glob` narrows the engrams \
                   this level returned, so on a truncated level it selects \
                   within the cut rather than across the whole folder, and it \
                   does not filter `folders` at all.",
    params(("domain" = String, Path, description = "The registered domain."), TreeQuery),
    responses(
        (
            status = 200,
            description = "The engine's own browse payload, unchanged.",
            body = Object,
            example = json!({
                "domain": "eng",
                "path": "/",
                "folders": ["notes"],
                "folder_counts": { "notes": 12 },
                "engrams": [{
                    "permalink": "alpha",
                    "title": "Alpha",
                    "type": "engram",
                    "status": "stable",
                    "path": "alpha.md"
                }],
                "truncated": false,
                "total": 1
            }),
        ),
        (
            status = 400,
            description = "The query string will not parse.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "The glob is not a valid pattern.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn tree(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiQuery(query): ApiQuery<TreeQuery>,
) -> Result<Json<Value>, ApiError> {
    let mut value = state
        .engine
        .browse_domain(
            &BrowseParams {
                domain,
                path: query.path,
                depth: query.depth,
                glob: query.glob,
            },
            &identity.scope(),
        )
        .await?;
    if reads_only(&identity) {
        value["read_only"] = json!(true);
    }
    Ok(Json(value))
}

/// `GET /domains/{domain}/manifest` - the domain's MANIFEST markdown as
/// written, so a client can render or edit the source rather than a reduction
/// of it.
///
/// The response carries an `ETag` of `"{checksum}-{version}"` over the
/// markdown, the same strong validator [`save_manifest`] compares an
/// `If-Match` against - which accepts the bare checksum too, see
/// [`super::if_match`] - so a client that means to edit the manifest can go
/// straight from this read to that write without a second round trip. The
/// version half exists because `sections` is read out of the markdown by
/// this binary rather than sent as written: a shape it gained across a
/// release (`sections` itself arrived in 0.18.3) would otherwise stay hidden
/// behind a 304 answered from a browser's pre-upgrade cache. When the
/// provisioning folders list artifacts, a short hash of that listing follows
/// after one more `-` (see [`manifest_etag`]), so a new artifact or a changed
/// optional mark is never masked by a 304 either.
///
/// In a domain that reviews changes a caller who holds a draft of the
/// MANIFEST reads that draft (`Engine::manifest_source_as`), the text their
/// next save is compared with.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/manifest",
    tag = "domains",
    operation_id = "get_domain_manifest",
    summary = "The domain's MANIFEST markdown as written.",
    description = "The source, not a reduction of it, so a client can render \
                   or edit it directly.\n\nThe response carries an `ETag` of \
                   `\"{checksum}-{version}\"`: the plain content checksum \
                   plus this binary's own version, so a shape `sections` \
                   gains across a release is never masked by a 304 answered \
                   from a browser's pre-upgrade cache. When the \
                   provisioning folders list artifacts, a short hash of \
                   that listing follows after one more `-`, so a new \
                   artifact or a changed optional mark is never masked by \
                   a 304 either; the body's `checksum` stays the \
                   MANIFEST's own. It is the same \
                   validator a later `PUT` compares an `If-Match` against, \
                   which accepts either this full tag or the bare checksum. \
                   `If-None-Match` naming the current tag answers 304 with \
                   no body, and `Cache-Control: no-cache` on both the 200 \
                   and the 304 keeps a stored copy revalidating instead of \
                   going heuristically fresh, so a save elsewhere is picked \
                   up on its next use. In a domain that reviews changes a \
                   caller who holds a draft of the MANIFEST reads that \
                   draft, which is what their next `PUT` is compared \
                   with.\n\n`sections` is what the core crate \
                   reads out of the source: the routing bullets and which of them an agent \
                   reads, the provisioning and tag alias declarations with \
                   every bullet that did not parse, and every frontmatter \
                   policy key with what it declares and what holds. `null` \
                   for `provisioning` or `tag_aliases` means the section is \
                   absent.\n\n`starters` and `starter_document` come from \
                   the core registry rather than from this document, so a \
                   client can show what a MANIFEST CAN say whether or not \
                   this one says any of it.\n\nA domain with no MANIFEST \
                   yet answers 200 with `missing: true`, empty markdown and \
                   the checksum of the empty text; a `PUT` carrying that \
                   checksum creates it.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "If-None-Match" = Option<String>,
            Header,
            description = "The quoted tag of a version already held: the \
                           bare checksum, `\"{checksum}-{version}\"`, or \
                           that tag with the listing hash after one more \
                           `-`. A match against the CURRENT tag answers 304 \
                           with no body.",
            example = "\"3f8a1c05e2-0.19.2\"",
        ),
    ),
    responses(
        (
            status = 200,
            description = "The manifest source beside the domain it belongs to.",
            body = ManifestResponse,
            headers(
                ("etag" = String, description = "The quoted \
                 `\"{checksum}-{version}\"` of the manifest as read, \
                 followed by `-` and a short hash of the artifact listing \
                 when the provisioning folders list any; the token a later \
                 `PUT` carries in `If-Match`."),
                ("cache-control" = String, description = "Always `no-cache`: \
                 store it, but revalidate before every use."),
            ),
            example = json!({
                "domain": "eng",
                "markdown": "---\ntitle: eng\n---\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions.\n",
                "checksum": "3f8a1c05e2",
                "missing": false,
                "sections": {
                    "scope": ["Everything about eng"],
                    "when_to_use": ["Route here for eng questions."],
                    "routing": "when_to_use",
                    "missing": [],
                    "provisioning": null,
                    "tag_aliases": null,
                    "policies": [
                        { "key": "generated_indexes", "declared": null, "effective": "local", "values": ["local", "shared"], "default": "local", "meaning": "Whether the generated folder listings travel with a share.", "changed_by": "manager" },
                        { "key": "sharing", "declared": null, "effective": "proposal", "values": ["proposal", "direct"], "default": "proposal", "meaning": "Whether a share opens a proposal for review or commits straight to the branch.", "changed_by": "manager" }
                    ],
                    "starters": [
                        { "section": "When to Use", "meaning": "Agents pick this domain by these bullets. Without one, nothing routes here.", "example": "## When to Use\n\n- Route here for questions about how our deployment pipeline works" },
                        { "section": "Scope", "meaning": "What belongs in this domain and what does not. Read for routing only when When to Use is empty.", "example": "## Scope\n\n- Infrastructure and deployment, not application code" },
                        { "section": "Provisioning", "meaning": "Folders this domain installs into an AI harness: skills, commands, agents or MCP configs.", "example": "## Provisioning\n\n- skills: skills" },
                        { "section": "Tag Aliases", "meaning": "Spellings that fold into one canonical tag, so a search for either finds both.", "example": "## Tag Aliases\n\n- k8s -> kubernetes" }
                    ],
                    "starter_document": "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Describe the knowledge this domain covers\n\n## When to Use\n\n- Describe when an agent should route here\n\n## Notes for Agents\n\n- Add guidance for agents working in this domain\n- Note the folder layout new engrams should reuse\n"
                }
            }),
        ),
        (
            status = 304,
            description = "`If-None-Match` names the current tag; no body \
                           is sent. Carries the `ETag` it matched and the same \
                           `Cache-Control`.",
        ),
        (
            status = 401,
            description = "No identity.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn manifest(
    State(state): State<RestState>,
    identity: Identity,
    headers: HeaderMap,
    ApiPath(domain): ApiPath<String>,
) -> Result<Response, ApiError> {
    // A MANIFEST is a domain's own text - its scope, its routing bullets -
    // so a caller who may not see the domain may not read it either, and is
    // told what a caller asking for a domain nobody registered is told.
    require_domain_read(&state, &identity, &domain).await?;
    // A domain with no MANIFEST yet answers like any other: empty markdown,
    // the empty text's checksum and `missing: true`, so the editor can offer
    // the starter document and its save creates the file. In a domain that
    // reviews changes a caller who holds a draft of it reads that draft: it
    // is what their next save is compared with.
    let source = state
        .engine
        .manifest_source_as(&domain, &identity.scope())
        .await?;
    // The listing is read from the source folders, not from the MANIFEST, so
    // it is read before the conditional check: the tag covers it too.
    let artifacts = state.engine.provision_listing(&domain);
    let checksum = manifest_checksum(&source.markdown);
    let tag = manifest_etag(&checksum, &artifacts);
    if if_none_match_matches(&headers, &tag) {
        let etag = HeaderValue::from_str(&format!("\"{tag}\""))
            .map_err(|_| ApiError::internal("the manifest's checksum is not a usable ETag"))?;
        // The validator and `Cache-Control`, no body: the shape is stated
        // once, on `if_none_match_matches`.
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (ETAG, etag),
                (CACHE_CONTROL, HeaderValue::from_static(REVALIDATE)),
            ],
        )
            .into_response());
    }
    let mut resp = manifest_response(
        &domain,
        source.markdown,
        source.missing,
        StatusCode::OK,
        None,
        artifacts,
    )?;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    Ok(resp)
}

/// What `GET` and `PUT /domains/{domain}/manifest` answer with: the source,
/// its checksum and the features the core crate reads out of it.
#[derive(Debug, Serialize, ToSchema)]
#[schema(description = "The MANIFEST source beside the domain it belongs to, \
                        its checksum, and the features parsed out of it: \
                        what an agent routes by, what the domain provisions, \
                        which tags fold into which, and every frontmatter \
                        policy key with what it declares and what holds.")]
pub struct ManifestResponse {
    /// The domain the MANIFEST introduces.
    #[schema(example = "eng")]
    pub domain: String,
    /// The MANIFEST markdown as written, frontmatter included.
    pub markdown: String,
    /// sha256 of the markdown, the token a later `PUT` carries in `If-Match`.
    #[schema(example = "3f8a1c05e2")]
    pub checksum: String,
    /// True when the domain has no MANIFEST yet. `markdown` is then empty,
    /// `checksum` is the checksum of the empty text, and a `PUT` carrying it
    /// as `If-Match` creates the MANIFEST.
    #[schema(example = false)]
    pub missing: bool,
    /// The features read out of the markdown.
    pub sections: ManifestSections,
}

/// The MANIFEST's features as the core crate reads them. Nothing here is
/// interpreted a second time, and a change goes through the editor: this is
/// a view of the source beside it.
#[derive(Debug, Serialize, ToSchema)]
pub struct ManifestSections {
    /// The `Scope` bullets; empty when the section is absent or empty.
    pub scope: Vec<String>,
    /// The `When to Use` bullets; empty when the section is absent or empty.
    pub when_to_use: Vec<String>,
    /// Which of the two an agent reads: `when_to_use`, or `scope` when When
    /// to Use is absent or empty, or `none` when both are.
    pub routing: RoutingSource,
    /// The required sections the MANIFEST lacks, by name: `Scope`, `When to
    /// Use`. Empty when both are there.
    pub missing: Vec<String>,
    /// The `Provisioning` section, or `null` when the MANIFEST has none.
    pub provisioning: Option<ProvisioningView>,
    /// The `Tag Aliases` section, or `null` when the MANIFEST has none.
    pub tag_aliases: Option<TagAliasesView>,
    /// Every MANIFEST configuration key the core crate knows, with what the
    /// frontmatter declares and what holds. Drawn from the policy registry, so
    /// a key added there appears here without a line of this file changing.
    /// Empty for a MANIFEST that did not parse: a document nobody can read
    /// declares nothing.
    pub policies: Vec<PolicyView>,
    /// Every MANIFEST section that carries meaning, with a line on what it
    /// does and an example that can be saved as it stands. Drawn from the
    /// core registry rather than from this document, so it is sent whether or
    /// not the MANIFEST declares any of them - and sent for a MANIFEST that
    /// did not parse too, which is the one a reader most needs explained.
    pub starters: Vec<StarterStanzaView>,
    /// A whole MANIFEST for a domain that has none worth the name: the same
    /// scaffold `domain init` writes, frontmatter and all.
    ///
    /// The scaffold rather than the stanzas joined together, because a
    /// document with no frontmatter fails verification on its first line and
    /// a seeded buffer that cannot be saved is a dead end. Named for this
    /// domain, so what the editor receives is ready as it stands.
    pub starter_document: String,
}

/// Which routing section an agent reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoutingSource {
    /// The `When to Use` bullets.
    WhenToUse,
    /// The `Scope` bullets, because `When to Use` is absent or empty.
    Scope,
    /// Nothing: both are absent or empty, and no agent can route here.
    None,
}

/// The `Provisioning` section: what parsed, and what did not.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProvisioningView {
    /// The declarations that parsed, in document order, one per kind.
    pub decls: Vec<ProvisioningDeclView>,
    /// The bullets that did not parse, or lost to an earlier duplicate.
    pub problems: Vec<ManifestProblem>,
    /// The artifacts the declared folders ship on the server's disk, by kind
    /// and key. No on or off: that is decided per machine, and the server's
    /// machine is not the reader's. Filled by the handlers from the engine, so the
    /// pure parse of the markdown leaves it empty.
    pub artifacts: Vec<ProvisioningArtifactView>,
}

/// One artifact a domain ships.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProvisioningArtifactView {
    /// The provisioning key, `<kind>/<name>`.
    #[schema(example = "skills/storm-warnings")]
    pub key: String,
    /// `skills`, `commands`, `agents` or `mcps`.
    #[schema(example = "skills")]
    pub kind: String,
    /// The key without its `<kind>/` prefix.
    #[schema(example = "storm-warnings")]
    pub name: String,
    /// True when the artifact is marked `metadata: { provision: optional }`.
    #[schema(example = false)]
    pub optional: bool,
}

/// One `kind: path` declaration.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProvisioningDeclView {
    /// `skills`, `commands`, `agents` or `mcps`.
    #[schema(example = "skills")]
    pub kind: String,
    /// The folder, relative to the MANIFEST, trailing slash trimmed.
    #[schema(example = "skills")]
    pub path: String,
}

/// A bullet the core crate flagged, kept verbatim beside why.
#[derive(Debug, Serialize, ToSchema)]
pub struct ManifestProblem {
    /// The category, in snake case: `malformed`, `unknown_type`,
    /// `invalid_path`, `duplicate_type`, `self_alias`, `duplicate_alias`,
    /// `non_canonical_target`, `chained_alias`.
    #[schema(example = "unknown_type")]
    pub kind: String,
    /// The bullet as written, without its dash.
    #[schema(example = "widgets: w")]
    pub bullet: String,
    /// Why it was flagged, in the crate's words.
    pub reason: String,
}

/// The `Tag Aliases` section: the mappings kept, and the bullets flagged.
#[derive(Debug, Serialize, ToSchema)]
pub struct TagAliasesView {
    /// The mappings kept, in document order.
    pub decls: Vec<TagAliasDeclView>,
    /// The bullets flagged. A non-canonical target or a chained alias is in
    /// both lists: kept, and flagged.
    pub problems: Vec<ManifestProblem>,
}

/// One `old -> canonical` mapping, both sides verbatim.
#[derive(Debug, Serialize, ToSchema)]
pub struct TagAliasDeclView {
    #[schema(example = "Multi_Word")]
    pub alias: String,
    #[schema(example = "multi-word")]
    pub canonical: String,
}

/// One MANIFEST policy key: the registry row beside what this MANIFEST says.
#[derive(Debug, Serialize, ToSchema)]
pub struct PolicyView {
    /// The frontmatter key.
    #[schema(example = "sharing")]
    pub key: String,
    /// `"choice"` (a closed set, shown as a dropdown) or `"text"` (free text,
    /// changed by a different flow: `domain_name` changes through a rename).
    #[schema(example = "choice")]
    pub kind: String,
    /// The value as the frontmatter writes it, or `null` when the key is absent.
    #[schema(example = "direct")]
    pub declared: Option<String>,
    /// The value that holds: absent and unrecognized both fall to `default`
    /// for a `"choice"` key. For the `"text"` key `domain_name`, an absent or
    /// invalid declaration falls to this domain's local name instead - there
    /// is no single stand-in value the way `default` is for a choice.
    #[schema(example = "direct")]
    pub effective: String,
    /// The values the key takes, in display order. Empty for a `"text"` key.
    pub values: Vec<String>,
    /// What an absent or unrecognized declaration is read as.
    #[schema(example = "proposal")]
    pub default: String,
    /// One line, present tense.
    pub meaning: String,
    /// Who may change it: `manager` (a manager of the domain, its owner or
    /// an instance admin) or `admin` (an instance admin).
    #[schema(example = "manager")]
    pub changed_by: String,
}

/// One MANIFEST section a reader can start: what it is for, and markdown
/// that parses as it stands.
#[derive(Debug, Serialize, ToSchema)]
pub struct StarterStanzaView {
    /// The H2 heading, as the parser matches it.
    #[schema(example = "Tag Aliases")]
    pub section: String,
    /// One line, present tense: what the section does.
    pub meaning: String,
    /// Markdown a person can save as it stands. The core crate's guard test
    /// parses every one of these back into the declaration it advertises.
    #[schema(example = "## Tag Aliases\n\n- k8s -> kubernetes")]
    pub example: String,
}

/// The startable sections, straight off the core registry. Nothing about this
/// document is read: the point of the list is what a MANIFEST CAN say, which
/// is the same list for every domain and for a document that will not parse.
fn starters() -> Vec<StarterStanzaView> {
    starter_stanzas()
        .iter()
        .map(|stanza| StarterStanzaView {
            section: stanza.section.to_string(),
            meaning: stanza.meaning.to_string(),
            example: stanza.example.to_string(),
        })
        .collect()
}

impl ManifestSections {
    /// The features of `markdown`, read the way the engine reads every
    /// MANIFEST. A source the format layer refuses (a null byte, a broken
    /// block) has no sections to speak of, and says so as a
    /// MANIFEST lacking both required sections rather than as a failure of
    /// the read: the markdown beside it is still the thing to fix, in the
    /// editor.
    pub fn of(markdown: &str, domain: &str) -> ManifestSections {
        // The same scaffold `domain init` writes, named for this domain. Read
        // off the clock rather than off the document: it is an offer, not a
        // reading of anything, and `recorded_at` is the day somebody takes it.
        let today = crystalline_core::time::today_utc().ymd();
        let starter_document = manifest_template(domain, &today);
        let ManifestFacts {
            scope,
            when_to_use,
            routing,
            missing,
            provisioning,
            tag_aliases,
            policies,
            ..
        } = manifest_facts(markdown, domain);
        ManifestSections {
            scope,
            when_to_use,
            routing: routing.into(),
            missing,
            provisioning: provisioning.map(|section| ProvisioningView {
                decls: section
                    .decls
                    .into_iter()
                    .map(|decl| ProvisioningDeclView {
                        kind: decl.kind,
                        path: decl.path,
                    })
                    .collect(),
                problems: section.problems.into_iter().map(Into::into).collect(),
                artifacts: Vec::new(),
            }),
            tag_aliases: tag_aliases.map(|section| TagAliasesView {
                decls: section
                    .decls
                    .into_iter()
                    .map(|decl| TagAliasDeclView {
                        alias: decl.alias,
                        canonical: decl.canonical,
                    })
                    .collect(),
                problems: section.problems.into_iter().map(Into::into).collect(),
            }),
            // Empty for a MANIFEST that did not parse: core says the same.
            policies: policies.into_iter().map(Into::into).collect(),
            // The starters are not read out of the document, so they
            // survive a document that cannot be read.
            starters: starters(),
            starter_document,
        }
    }
}

impl From<PolicyRow> for PolicyView {
    fn from(row: PolicyRow) -> PolicyView {
        PolicyView {
            key: row.key,
            kind: row.kind,
            declared: row.declared,
            effective: row.effective,
            values: row.values,
            default: row.default,
            meaning: row.meaning,
            changed_by: row.changed_by,
        }
    }
}

impl From<RoutingSection> for RoutingSource {
    fn from(routing: RoutingSection) -> RoutingSource {
        match routing {
            RoutingSection::WhenToUse => RoutingSource::WhenToUse,
            RoutingSection::Scope => RoutingSource::Scope,
            RoutingSection::None => RoutingSource::None,
        }
    }
}

impl From<ManifestProblemRow> for ManifestProblem {
    fn from(row: ManifestProblemRow) -> ManifestProblem {
        ManifestProblem {
            kind: row.kind,
            bullet: row.bullet,
            reason: row.reason,
        }
    }
}

/// What `PUT /domains/{domain}/manifest` takes: the complete MANIFEST source.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(description = "The full MANIFEST markdown as the editor holds it, \
                        written verbatim apart from line endings, which are \
                        stored as LF: nothing here rebuilds the frontmatter \
                        or stamps provenance.")]
pub struct SaveManifestBody {
    /// The full MANIFEST markdown as the editor holds it.
    #[schema(
        example = "---\ntitle: eng\n---\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions.\n"
    )]
    markdown: String,
    /// `"keep"` when the text changes `domain_name` and the links should
    /// keep their spelling ("Save without renaming"): the rename question
    /// is recorded as already answered, so no banner follows. Left out, a
    /// changed name is asked about after the next sync.
    #[serde(default)]
    #[schema(example = "keep")]
    rename: Option<String>,
}

/// `PUT /domains/{domain}/manifest` - save a domain's MANIFEST markdown
/// verbatim, guarded by the `If-Match` token of the version being replaced.
///
/// A manager's, not an editor's: a manager of the domain, its owner or an
/// instance admin, the domain right Manage read uncapped by the instance
/// role (`Engine::require_manifest_saver`). A MANIFEST holds the domain's
/// routing and its policies, and managing the domain is what changes them,
/// so an instance viewer who manages a private domain saves it. A save that
/// changes a policy key the registry marks `admin` still needs an instance
/// admin, as on the policies PATCH. An editor still edits the routing and
/// the sections through the engram routes.
///
/// The same three answers `engrams::save` is held to, because the guard is
/// the same contract: 428 with no `If-Match`, 412 with a stale one (carrying
/// the version the server holds now, so a client can merge), 200 with the new
/// version and its `ETag` once it lands. In a domain that reviews changes
/// the save is the caller's draft, as the policies PATCH is, for a manager
/// and an instance admin alike.
#[utoipa::path(
    put,
    path = "/api/v1/domains/{domain}/manifest",
    tag = "domains",
    operation_id = "save_domain_manifest",
    summary = "Save a domain's MANIFEST markdown, guarded by If-Match.",
    description = "The text lands verbatim, frontmatter included, apart from \
                   line endings, which are stored as LF, guarded the \
                   same way an engram save is: 428 with no `If-Match`, 412 \
                   when the token is stale (carrying the version the server \
                   holds now), 200 once it lands. A read-only instance \
                   answers 403 ahead of the precondition check, so it is \
                   never 428. A MANIFEST that is not there yet is created by \
                   a save whose `If-Match` is the checksum the read answered \
                   for it, the checksum of the empty text. In a domain that \
                   reviews changes the save is the caller's draft, as the \
                   policies PATCH is: the domain's MANIFEST keeps its text, \
                   the answer carries the draft and adds `draft: true`.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "If-Match" = String,
            Header,
            description = "The quoted `ETag` of the version being replaced, \
                           from the manifest read: the bare checksum, \
                           `\"{checksum}-{version}\"` or that tag with the \
                           listing hash, every form compared by checksum \
                           only.",
            example = "\"3f8a1c05e2-0.19.2\"",
        ),
    ),
    request_body = SaveManifestBody,
    responses(
        (
            status = 200,
            description = "The manifest as saved, mirroring the GET shape.",
            body = ManifestResponse,
            headers(("etag" = String, description = "The quoted \
                     `\"{checksum}-{version}\"` of the manifest as saved, \
                     followed by `-` and a short hash of the artifact \
                     listing when there is one; the token the next save \
                     carries.")),
            example = json!({
                "domain": "eng",
                "markdown": "---\ntitle: eng\n---\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions.\n",
                "checksum": "3f8a1c05e2",
                "missing": false,
                "sections": {
                    "scope": ["Everything about eng"],
                    "when_to_use": ["Route here for eng questions."],
                    "routing": "when_to_use",
                    "missing": [],
                    "provisioning": null,
                    "tag_aliases": null,
                    "policies": [
                        { "key": "generated_indexes", "declared": null, "effective": "local", "values": ["local", "shared"], "default": "local", "meaning": "Whether the generated folder listings travel with a share.", "changed_by": "manager" },
                        { "key": "sharing", "declared": null, "effective": "proposal", "values": ["proposal", "direct"], "default": "proposal", "meaning": "Whether a share opens a proposal for review or commits straight to the branch.", "changed_by": "manager" }
                    ],
                    "starters": [
                        { "section": "When to Use", "meaning": "Agents pick this domain by these bullets. Without one, nothing routes here.", "example": "## When to Use\n\n- Route here for questions about how our deployment pipeline works" },
                        { "section": "Scope", "meaning": "What belongs in this domain and what does not. Read for routing only when When to Use is empty.", "example": "## Scope\n\n- Infrastructure and deployment, not application code" },
                        { "section": "Provisioning", "meaning": "Folders this domain installs into an AI harness: skills, commands, agents or MCP configs.", "example": "## Provisioning\n\n- skills: skills" },
                        { "section": "Tag Aliases", "meaning": "Spellings that fold into one canonical tag, so a search for either finds both.", "example": "## Tag Aliases\n\n- k8s -> kubernetes" }
                    ],
                    "starter_document": "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Describe the knowledge this domain covers\n\n## When to Use\n\n- Describe when an agent should route here\n\n## Notes for Agents\n\n- Add guidance for agents working in this domain\n- Note the folder layout new engrams should reuse\n"
                }
            }),
        ),
        (
            status = 400,
            description = "`If-Match` carries more than one entity tag: this \
                           surface expects exactly one strong checksum, not a \
                           comma-separated list.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one: an identity with \
                           no account behind it never writes.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller is not a manager of the domain, its \
                           owner or an instance admin, is off their write \
                           list, changes a policy key only an admin changes, \
                           did not echo its CSRF token, this instance is \
                           read-only, or the trusted-header identity names a \
                           disabled account. All of these are answered ahead \
                           of the precondition check, so they are never 428.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 412,
            description = "The `If-Match` token is stale. The body carries \
                           the version the server holds now, so a client can \
                           merge.",
            body = ConflictDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 413,
            description = "The document is over the 10 MiB limit this API \
                           accepts.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 415,
            description = "The body is not `application/json`.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "The document carries no frontmatter block, so it \
                           is not a MANIFEST.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 428,
            description = "No `If-Match` arrived. The token comes from the \
                           manifest read.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn save_manifest(
    State(state): State<RestState>,
    identity: Identity,
    headers: HeaderMap,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<SaveManifestBody>,
) -> Result<Response, ApiError> {
    // An account first: the anonymous viewer is told to log in (401), as
    // on every other write here.
    identity.require_account()?;
    let scope = identity.scope();
    state.engine.require_domain(&domain, &scope).await?;
    // Before the If-Match parse, not after: the same reasoning as
    // `engrams::save`'s own read-only check.
    crate::refuse_read_only(&state)?;
    // The engine's own gate for this save, asked before the If-Match parse
    // so a caller who may not save gets the 403 and never the 428: a manager
    // of the domain, its owner or an instance admin, read uncapped by the
    // instance role, and the write list's sentence for a manager off it.
    state.engine.require_manifest_saver(&domain, &scope).await?;
    // A key the registry marks `admin` needs an instance admin, here as on
    // the policies PATCH, ahead of the If-Match parse; the engine's save asks
    // it again. Compared with the MANIFEST as it is now, so a save that only
    // restates such a key needs no admin.
    let base = state.engine.manifest_source(&domain).await?.markdown;
    let changed = crystalline_core::changed_policy_keys(&domain, &base, &body.markdown);
    if names_an_admin_key(policy_registry(), changed.iter().copied()) {
        identity.require_admin()?;
    }
    let token = if_match(&headers)?;
    let keep_name = match body.rename.as_deref() {
        None => false,
        Some("keep") => true,
        Some(other) => {
            return Err(ApiError::unprocessable(format!(
                "rename must be \"keep\" or left out, not \"{other}\"; finish a rename with \
                 POST /domains/{{domain}}/rename/finish once the MANIFEST is saved"
            )));
        }
    };
    match state
        .engine
        .save_manifest(
            &domain,
            &body.markdown,
            &token,
            &identity.scope(),
            keep_name,
        )
        .await
    {
        // What landed is what the engine answers with: the LF form of what
        // was sent in the folder, the draft as stored in a domain that
        // reviews changes, which then also says `draft: true`.
        Ok(saved) => {
            let markdown = saved["markdown"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| crystalline_core::to_lf(&body.markdown).into_owned());
            let extra =
                (saved["draft"] == Value::Bool(true)).then_some(("draft", Value::Bool(true)));
            manifest_response(
                &domain,
                markdown,
                false,
                StatusCode::OK,
                extra,
                state.engine.provision_listing(&domain),
            )
        }
        // The same stale-edit translation `engrams::save` makes, repeated
        // rather than shared for the same reason.
        Err(EngineError::Conflict(message)) if message.starts_with(STALE_EDIT) => {
            // Read through `manifest_source_as`, so a stale token on a
            // MANIFEST that is still missing is a 412 against the empty text,
            // not a 404, and in a reviewing domain against the caller's draft,
            // which is what the save was compared with.
            let current = state
                .engine
                .manifest_source_as(&domain, &scope)
                .await?
                .markdown;
            let checksum = manifest_checksum(&current);
            Ok(precondition_failed(
                message,
                &manifest_etag(&checksum, &state.engine.provision_listing(&domain)),
                crystalline_core::to_lf(&current).into_owned(),
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// What `PATCH /domains/{domain}/manifest` takes: registry keys to values.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(
    description = "One or more MANIFEST policy keys to the value each should \
                   hold, for example {\"sharing\": \"direct\"}. Every key is \
                   validated before the first is written."
)]
pub struct SetPoliciesBody(pub std::collections::BTreeMap<String, String>);

/// `PATCH /domains/{domain}/manifest` - set one or more MANIFEST policy keys
/// through the engine's edit path, so disk, index, an unshared local change
/// on a team domain and a draft in a reviewing domain all follow.
///
/// Gates, in order: read-only, an account, the domain (a hidden one is the
/// 404), the admin role for a key the registry marks `admin`, then per key
/// the domain right Manage (the engine's `require_policy_writer`, read
/// uncapped by the instance role, so an instance viewer who manages a
/// private domain changes its policies). No `If-Match`: the write is one
/// keyed line and the engine's compare-and-write serializes it against a
/// concurrent editor save, whose later whole-document `PUT` still gets its
/// 412.
#[utoipa::path(
    patch,
    path = "/api/v1/domains/{domain}/manifest",
    tag = "domains",
    operation_id = "set_domain_policies",
    summary = "Set one or more MANIFEST policy keys.",
    description = "A manager of the domain, its owner or an instance admin changes the MANIFEST's \
                   configuration keys - `generated_indexes`, `sharing` - without \
                   editing the document: each key becomes one frontmatter line, \
                   every other line stands, and the `generated` block is stamped \
                   as on any edit. On a team domain the MANIFEST becomes an \
                   unshared local change the next share carries; in a domain \
                   that reviews changes the write lands in the caller's own \
                   draft of the MANIFEST and the response says `draft: true`, \
                   the domain's policy changing only when that draft lands. An \
                   unknown key, a value the key does not take, or an empty \
                   object is 422 and writes nothing, even beside a good key.",
    params(("domain" = String, Path, description = "The registered domain.")),
    request_body = SetPoliciesBody,
    responses(
        (
            status = 200,
            description = "The manifest as it now reads for this caller, mirroring the \
                           GET shape, plus `draft: true` when it is the caller's draft, \
                           and a `note` when the change switched the Reflection off on \
                           a domain connected to GitHub: \"share changes\" then offers \
                           the files in `reflections/` as engram changes.",
            body = ManifestResponse,
            headers(("etag" = String, description = "The quoted `\"{checksum}-{version}\"` of the manifest as it now reads, followed by `-` and a short hash of the artifact listing when there is one.")),
            example = json!({
                "domain": "kb",
                "markdown": "---\ntitle: kb\nsharing: direct\n---\n\n## Scope\n\n- Everything about kb\n\n## When to Use\n\n- Route here for kb questions.\n",
                "checksum": "3f8a1c05e2",
                "missing": false,
                "sections": {
                    "scope": ["Everything about kb"],
                    "when_to_use": ["Route here for kb questions."],
                    "routing": "when_to_use",
                    "missing": [],
                    "provisioning": null,
                    "tag_aliases": null,
                    "policies": [
                        { "key": "generated_indexes", "declared": null, "effective": "local", "values": ["local", "shared"], "default": "local", "meaning": "Whether the generated folder listings travel with a share.", "changed_by": "manager" },
                        { "key": "sharing", "declared": "direct", "effective": "direct", "values": ["proposal", "direct"], "default": "proposal", "meaning": "Whether a share opens a proposal for review or commits straight to the branch.", "changed_by": "manager" }
                    ],
                    "starters": [
                        { "section": "When to Use", "meaning": "Agents pick this domain by these bullets. Without one, nothing routes here.", "example": "## When to Use\n\n- Route here for questions about how our deployment pipeline works" },
                        { "section": "Scope", "meaning": "What belongs in this domain and what does not. Read for routing only when When to Use is empty.", "example": "## Scope\n\n- Infrastructure and deployment, not application code" },
                        { "section": "Provisioning", "meaning": "Folders this domain installs into an AI harness: skills, commands, agents or MCP configs.", "example": "## Provisioning\n\n- skills: skills" },
                        { "section": "Tag Aliases", "meaning": "Spellings that fold into one canonical tag, so a search for either finds both.", "example": "## Tag Aliases\n\n- k8s -> kubernetes" }
                    ],
                    "starter_document": "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Describe the knowledge this domain covers\n\n## When to Use\n\n- Describe when an agent should route here\n\n## Notes for Agents\n\n- Add guidance for agents working in this domain\n- Note the folder layout new engrams should reuse\n"
                }
            }),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "This instance is read-only (answered ahead of \
                           validation), the caller is not a manager of the \
                           domain, its owner or an instance admin, is off \
                           their write list, the key needs an admin, or the \
                           request did not echo its CSRF token.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or none this caller may see.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 415,
            description = "The body is not `application/json`.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "An unknown key (the detail names the registry \
                           keys), a value the key does not take (the detail \
                           names the allowed values), or an empty object. \
                           Nothing was written.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn set_domain_policies(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<SetPoliciesBody>,
) -> Result<Response, ApiError> {
    super::refuse_read_only(&state)?;
    identity.require_account()?;
    // The domain first, so a hidden one is the 404 an unregistered one is.
    // The right is the engine's: each key needs the domain right Manage,
    // read uncapped by the instance role, so an instance viewer who manages
    // a private domain changes its policies.
    super::require_domain_read(&state, &identity, &domain).await?;
    // The admin gate is asked here first, and the engine asks it again
    // with the write list. No key needs it today.
    if names_an_admin_key(policy_registry(), body.0.keys().map(String::as_str)) {
        identity.require_admin()?;
    }
    let changes: Vec<(String, String)> = body.0.into_iter().collect();
    let written = state
        .engine
        .set_manifest_policies(&domain, &changes, &identity.scope())
        .await?;
    let markdown = written["markdown"].as_str().unwrap_or_default().to_string();
    // Said only when it is true: an ordinary domain's answer is the GET shape
    // exactly. A draft and the switch-off note never come together, since
    // the note is only said of a switch that is in effect.
    let extra = if written["draft"] == Value::Bool(true) {
        Some(("draft", Value::Bool(true)))
    } else {
        written
            .get("note")
            .filter(|note| note.is_string())
            .map(|note| ("note", note.clone()))
    };
    manifest_response(
        &domain,
        markdown,
        false,
        StatusCode::OK,
        extra,
        state.engine.provision_listing(&domain),
    )
}

/// Whether any of `keys` is one `registry` marks [`PolicyRole::Admin`]: a
/// key only an instance admin changes. One rule for the policies PATCH,
/// which asks it of the keys it was sent, and the MANIFEST save, which asks
/// it of the keys the save changes. The registry is a parameter so a test
/// can hand it a key marked `admin`; today none is.
///
/// [`PolicyRole::Admin`]: crystalline_core::PolicyRole::Admin
fn names_an_admin_key<'a>(
    registry: &[crystalline_core::PolicyKey],
    mut keys: impl Iterator<Item = &'a str>,
) -> bool {
    keys.any(|key| {
        registry
            .iter()
            .any(|spec| spec.key == key && spec.changed_by == crystalline_core::PolicyRole::Admin)
    })
}

/// The prefix every refused compare-and-swap opens with, wherever the
/// comparison happened. See `engine::stale_edit_message`, the same seam
/// `engrams::STALE_EDIT` classifies on, spelled again here rather than
/// shared across the two modules.
const STALE_EDIT: &str = "stale edit";

/// The manifest response both the GET and the PUT answer with: the domain,
/// the markdown, its checksum, and the same checksum again - versioned and
/// covering the artifact listing, see [`manifest_etag`] - as a quoted `ETag`
/// header. One shape for a manifest on
/// this surface, so a client that has just saved one holds what the GET route
/// would have given it.
///
/// The sections are read from the markdown on every answer, a save's
/// included, so a client that just saved holds the features of what it saved.
///
/// `extra` is one more top-level key beside the documented shape, which
/// [`set_domain_policies`] and [`save_manifest`] pass: its `draft` says the
/// write landed in the caller's own draft rather than in the domain, and
/// (from the PATCH only) its `note` what a
/// Reflection switch-off on a domain connected to GitHub means for sharing. A key rather than a field of
/// [`ManifestResponse`], because the other two answers have nothing to say
/// about drafts and would carry it as noise.
fn manifest_response(
    domain: &str,
    markdown: String,
    missing: bool,
    status: StatusCode,
    extra: Option<(&str, Value)>,
    artifacts: Vec<ArtifactListing>,
) -> Result<Response, ApiError> {
    // The checksum is of the MANIFEST as it is stored, the token a save
    // compares; the markdown handed back is LF, whatever the file holds.
    let checksum = manifest_checksum(&markdown);
    let markdown = crystalline_core::to_lf(&markdown).into_owned();
    let etag = HeaderValue::from_str(&format!("\"{}\"", manifest_etag(&checksum, &artifacts)))
        .map_err(|_| ApiError::internal("the manifest's checksum is not a usable ETag"))?;
    let mut sections = ManifestSections::of(&markdown, domain);
    if let Some(provisioning) = sections.provisioning.as_mut() {
        provisioning.artifacts = artifacts
            .into_iter()
            .map(|row| ProvisioningArtifactView {
                key: row.key,
                kind: row.kind.id().to_string(),
                name: row.name,
                optional: row.optional,
            })
            .collect();
    }
    let payload = ManifestResponse {
        domain: domain.to_string(),
        markdown,
        checksum,
        missing,
        sections,
    };
    let mut resp = match extra {
        None => (status, Json(payload)).into_response(),
        Some((key, value)) => {
            let mut body = serde_json::to_value(payload)
                .map_err(|_| ApiError::internal("the manifest response could not be shaped"))?;
            body[key] = value;
            (status, Json(body)).into_response()
        }
    };
    resp.headers_mut().insert(ETAG, etag);
    Ok(resp)
}

/// The `ETag` a manifest answer carries: the [`versioned_etag`] of the
/// MANIFEST's checksum, and, when the provisioning folders list any
/// artifact, a short hash of that listing after one more `-`.
///
/// The listing is read from the source folders on every answer, so a new
/// artifact or a changed optional mark must change the validator, or a
/// conditional read would answer 304 and leave the Provisioning card on the
/// old list. The body's `checksum` stays the MANIFEST's own: it is the token
/// a save compares, and [`super::if_match`] reads only the part before the
/// first `-`, so a save carrying this full tag still works. With no
/// artifacts the tag keeps its plain shape.
fn manifest_etag(checksum: &str, artifacts: &[ArtifactListing]) -> String {
    let tag = versioned_etag(checksum);
    if artifacts.is_empty() {
        return tag;
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for row in artifacts {
        hasher.update(row.key.as_bytes());
        hasher.update(if row.optional { b"\x01" } else { b"\x00" });
    }
    let digest = crystalline_index::hex_lower(&hasher.finalize());
    format!("{tag}-{}", &digest[..16])
}

/// The manifest's strong validator: sha256 of the markdown, the same token the
/// engine's save compares. Computed here because the manifest read is a plain
/// string, not an engine read payload that already carries a checksum.
fn manifest_checksum(markdown: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(markdown.as_bytes());
    crystalline_index::hex_lower(&hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The admin gate the policies PATCH and the MANIFEST save share. No
    /// registry key is `admin` today, so a stand-in registry holds one.
    #[test]
    fn an_admin_key_among_the_keys_needs_an_admin() {
        let registry = [
            crystalline_core::PolicyKey {
                key: "guarded",
                kind: crystalline_core::PolicyKind::Choice,
                values: &["on", "off"],
                default: "off",
                meaning: "A stand-in key only an admin changes.",
                changed_by: crystalline_core::PolicyRole::Admin,
            },
            crystalline_core::PolicyKey {
                key: "sharing",
                kind: crystalline_core::PolicyKind::Choice,
                values: &["proposal", "direct"],
                default: "proposal",
                meaning: "A stand-in manager key.",
                changed_by: crystalline_core::PolicyRole::Manager,
            },
        ];
        assert!(names_an_admin_key(&registry, ["guarded"].into_iter()));
        assert!(names_an_admin_key(
            &registry,
            ["sharing", "guarded"].into_iter()
        ));
        assert!(!names_an_admin_key(&registry, ["sharing"].into_iter()));
        assert!(!names_an_admin_key(&registry, std::iter::empty()));
        assert!(!names_an_admin_key(&registry, ["unknown"].into_iter()));
        // The real registry marks no key `admin`, so neither route asks for
        // an admin today.
        assert!(!names_an_admin_key(
            policy_registry(),
            policy_registry().iter().map(|spec| spec.key)
        ));
    }

    /// A MANIFEST that declares every policy key and every section, with one
    /// bad bullet in each of the two sections that keep problems.
    pub(super) const EVERY_SECTION: &str = "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\ngenerated_indexes: shared\nsharing: direct\ndomain_name: engineering\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n\n## Provisioning\n\n- skills: skills\n- widgets: w\n\n## Tag Aliases\n\n- k8s -> kubernetes\n- Kube -> k8s\n";

    /// A source the format layer refuses: a null byte.
    const UNPARSED: &str = "---\ntype: manifest\n---\n\0\n";

    /// A MANIFEST that routes by Scope (no When to Use), declares a choice
    /// value `sharing` does not take, and carries every other problem kind:
    /// malformed, invalid_path and duplicate_type in Provisioning; malformed,
    /// self_alias, duplicate_alias and non_canonical_target in Tag Aliases.
    const EVERY_PROBLEM: &str = "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\nsharing: sometimes\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## Provisioning\n\n- skills\n- agents: /etc/agents\n- commands: cmds\n- commands: more\n\n## Tag Aliases\n\n- k8s kubernetes\n- Kube -> kube\n- ops -> operations\n- ops -> devops\n- Docs -> Docs_Team\n";

    const GOLDEN: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/testdata/manifest_sections.golden.json"
    );

    fn listing_row(key: &str, optional: bool) -> ArtifactListing {
        let (kind, name) = crystalline_core::provision::parse_artifact_key(key).unwrap();
        ArtifactListing {
            kind,
            key: key.to_string(),
            name: name.to_string(),
            optional,
        }
    }

    /// No artifacts keep the plain versioned tag; a listing adds a hash that
    /// moves with a new artifact and with a changed mark, and a save carrying
    /// the full tag still names the bare checksum.
    #[test]
    fn the_manifest_etag_follows_the_listing_and_keeps_the_save_checksum() {
        let plain = manifest_etag("abc123", &[]);
        assert_eq!(plain, versioned_etag("abc123"));

        let one = manifest_etag("abc123", &[listing_row("skills/tide", false)]);
        let two = manifest_etag(
            "abc123",
            &[
                listing_row("skills/tide", false),
                listing_row("skills/storm", false),
            ],
        );
        let marked = manifest_etag("abc123", &[listing_row("skills/tide", true)]);
        assert!(one.starts_with(&format!("{plain}-")), "{one}");
        assert_ne!(one, two);
        assert_ne!(one, marked);
        assert_eq!(
            one,
            manifest_etag("abc123", &[listing_row("skills/tide", false)])
        );

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::IF_MATCH,
            HeaderValue::from_str(&format!("\"{one}\"")).unwrap(),
        );
        assert_eq!(super::super::if_match(&headers).unwrap(), "abc123");
    }

    /// The sections for the fixture, the starter document masked: it carries
    /// today's date.
    fn sections_json(markdown: &str) -> serde_json::Value {
        let mut value = serde_json::to_value(ManifestSections::of(markdown, "eng")).unwrap();
        value["starter_document"] = serde_json::json!("<masked>");
        value
    }

    /// Writes the golden from the code as it is. Run once, before the rows
    /// move, and commit the file it writes.
    #[test]
    #[ignore = "writes the golden; run by hand before a refactor"]
    fn write_manifest_sections_golden() {
        let golden = serde_json::json!({
            "every_section": sections_json(EVERY_SECTION),
            "every_problem": sections_json(EVERY_PROBLEM),
            "unparsed": sections_json(UNPARSED),
            "no_frontmatter": sections_json("no frontmatter at all\n"),
            "empty": sections_json(""),
        });
        std::fs::create_dir_all(std::path::Path::new(GOLDEN).parent().unwrap()).unwrap();
        std::fs::write(
            GOLDEN,
            serde_json::to_string_pretty(&golden).unwrap() + "\n",
        )
        .unwrap();
    }

    /// The REST sections are byte for byte what they were before the rows
    /// moved to core.
    #[test]
    fn the_manifest_sections_match_the_golden() {
        let golden: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(GOLDEN).unwrap()).unwrap();
        assert_eq!(golden["every_section"], sections_json(EVERY_SECTION));
        assert_eq!(golden["unparsed"], sections_json(UNPARSED));
        assert_eq!(
            golden["no_frontmatter"],
            sections_json("no frontmatter at all\n")
        );
        assert_eq!(golden["empty"], sections_json(""));
        assert_eq!(golden["every_problem"], sections_json(EVERY_PROBLEM));
    }

    /// The fourth source covers what the other three do not.
    #[test]
    fn the_every_problem_source_shows_every_kind() {
        let value = sections_json(EVERY_PROBLEM);
        assert_eq!(value["routing"], "scope");
        let sharing = value["policies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == "sharing")
            .unwrap();
        assert_eq!(sharing["declared"], "sometimes");
        assert_eq!(sharing["effective"], "proposal");
        let kinds = |section: &str| -> Vec<String> {
            value[section]["problems"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["kind"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            kinds("provisioning"),
            ["malformed", "invalid_path", "duplicate_type"]
        );
        assert_eq!(
            kinds("tag_aliases"),
            [
                "malformed",
                "self_alias",
                "duplicate_alias",
                "non_canonical_target"
            ]
        );
    }

    /// One source: the policies REST sends are the rows core builds.
    #[test]
    fn the_rest_rows_are_the_core_rows() {
        let rest = sections_json(EVERY_SECTION);
        let core = crystalline_core::manifest_view::manifest_facts(EVERY_SECTION, "eng");
        assert_eq!(
            rest["policies"],
            serde_json::to_value(&core.policies).unwrap()
        );
        assert_eq!(rest["routing"], serde_json::to_value(core.routing).unwrap());
        assert_eq!(
            rest["missing"],
            serde_json::to_value(&core.missing).unwrap()
        );
    }
}
