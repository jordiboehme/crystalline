//! The ways a client reaches an engram: a filtered listing of a domain, one
//! engram in full, a new one, and a full-document save of one that exists.
//!
//! The reads hand the engine's own JSON over unchanged, so this API and the MCP
//! tools answer with one payload rather than two shapes that drift. The detail
//! route adds exactly one thing on top: an `ETag` (see [`etag`]), so a client
//! that later wants to write back can say which version it read. The tag
//! carries this binary's own version alongside the checksum, since this JSON
//! shape is read out of the engine rather than sent as written and has
//! changed between releases before.
//!
//! The two writes are the first content mutations on this surface, so the rules
//! they are held to are written down here rather than left to be re-derived by
//! whatever route lands next:
//!
//! 1. **Editor only, in the handler.** [`super::auth::guard`] enforces viewer
//!    and nothing more, so both handlers open with [`Identity::require_editor`].
//!    That is also what refuses the anonymous viewer: an identity with no
//!    account behind it can never write, whatever `auth.anonymous` allows it to
//!    read.
//! 2. **Cross-site protection is the middleware's.** Every unsafe method from
//!    an account-bearing identity must echo its session's CSRF token; see
//!    `check_csrf`. Nothing here re-implements that check or exempts itself
//!    from it.
//! 3. **Read-only is answered before preconditions.** [`save`] refuses a
//!    read-only instance ahead of parsing `If-Match`, so an instance that
//!    refuses writes answers 403 rather than sending a client to fetch an ETag
//!    for a write that can never land. The engine refuses too, but only after
//!    the header parse would already have answered 428.

use axum::Json;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, ETAG, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::Value;
use utoipa::IntoParams;

use super::auth::Identity;
use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, ConflictDetail, ProblemDetail, REVALIDATE, RestState,
    csv, if_match, if_none_match_matches, precondition_failed, require_domain_write,
    require_domain_write_at, versioned_etag,
};
use crate::engine::EngineError;
use crate::params::{
    DeleteParams, MoveParams, ReadParams, RetireParams, SaveParams, SearchParams, WriteParams,
};
use crate::similar::SimilarProbe;
use crystalline_index::SearchOrder;

/// The query string `GET /domains/{domain}/engrams` takes: the filter side of
/// [`SearchParams`], minus the domain the path already names and minus the
/// free-text query, which belongs to the search endpoint rather than a listing.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// Filter by `type`.
    #[serde(rename = "type", default)]
    #[param(example = "decision")]
    engram_type: Option<String>,
    /// Filter by `status`.
    #[serde(default)]
    #[param(example = "stable")]
    status: Option<String>,
    /// Require all of these tags, comma separated. A URL is a string, so the
    /// repeated-parameter form a `Vec` would need is not on offer here; the
    /// list is split on the way in.
    #[serde(default)]
    #[param(example = "eng,nested")]
    tags: Option<String>,
    /// Only engrams recorded on or after this ISO date.
    #[serde(default)]
    #[param(example = "2026-01-31")]
    after: Option<String>,
    /// Only engrams filed under this domain-relative folder, the folder and
    /// everything below it. A folder rather than a string prefix: `notes`
    /// takes `notes/deep/y.md` and never `notes-misc/z.md`. Absent or empty
    /// is the whole domain.
    ///
    /// The `total` beside the hits counts this folder recursively, at any
    /// depth, which is the number to show when promising a folder's size. The
    /// tree endpoint counts one level and reports a smaller one.
    #[serde(default)]
    #[param(example = "notes")]
    path: Option<String>,
    /// The order of the listing: `recorded` (the default) is by the date each
    /// engram was recorded, an undated one last whichever way it runs; `path`
    /// is by path in byte order. Anything else is a 400 naming this parameter.
    #[serde(default)]
    #[param(example = "recorded")]
    sort: Option<String>,
    /// The direction: `asc` or `desc`. Defaults to `desc` for `recorded`
    /// (newest first) and `asc` for `path` (A to Z). Anything else is a 400
    /// naming this parameter.
    #[serde(default)]
    #[param(example = "desc")]
    dir: Option<String>,
    /// One-based page number. Defaults to 1.
    #[serde(default)]
    #[param(example = 1)]
    page: Option<usize>,
    /// Page size. Defaults to 10.
    #[serde(default)]
    #[param(example = 10)]
    limit: Option<usize>,
}

/// `GET /domains/{domain}/engrams` - one domain's engrams, filtered by
/// frontmatter and paged, which is what a browsing client lists from.
///
/// This is `search_engrams` with no query text: a filter-only search, so the
/// answer carries the engine's own page envelope (`total`, `page`, `limit`,
/// `count`, `hits`) and a client pages it the way it pages a search.
///
/// `path` scopes it to one folder, which is what a folder view pages from: the
/// folder is pushed into SQL beside the other filters, so `total` stays exact
/// under it and a folder holding thousands of engrams costs one page rather
/// than the folder. The tree endpoint still owns the navigation view - a level
/// of folders and their children - while this one owns the listing, paged and
/// filtered; neither reimplements the other.
///
/// A domain nobody registered is a 404, like the tree and manifest routes
/// beside it: a path segment names a resource, and a resource that does not
/// exist is missing, while query filters may legitimately filter to nothing. So
/// an unknown domain answers 404 and a registered domain that holds nothing
/// answers an empty page, two states a client can tell apart. The check is
/// [`crate::engine::Engine::require_domain`], the same resolution the tree
/// route's own verb opens with; `search_engrams` is left alone, because an
/// unmatched name in its `domains` filter really is just a narrower filter, and
/// that verb is shared with the MCP tool.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/engrams",
    tag = "engrams",
    operation_id = "list_engrams",
    summary = "One domain's engrams, filtered by frontmatter and paged.",
    description = "A filter-only search, so the answer carries the same page \
                   envelope a search does and a client pages it the same \
                   way.\n\n`path` scopes the listing to one folder, the folder \
                   and everything below it, and it is a folder rather than a \
                   string prefix: `notes` takes `notes/deep/y.md` and never \
                   `notes-misc/z.md`. The total stays exact under it, so a \
                   folder holding thousands of engrams costs one page rather \
                   than the folder.\n\nUnder `path`, `total` counts the folder \
                   recursively - every engram below it at any depth - which is \
                   the number to show when promising a folder's size. The tree \
                   endpoint's `total` counts a single level and is \
                   deliberately smaller, because it states a fact about the \
                   level it drew rather than a promise about the folder. The \
                   tree still owns the navigation view and this one owns the \
                   listing.\n\n`sort` and `dir` order the page: `recorded` \
                   (the default) is by the date each engram was recorded, \
                   newest first unless `dir=asc`, an undated engram last \
                   either way; `path` is by path in byte order, A to Z unless \
                   `dir=desc`. Both are pushed into the query beside the \
                   filters, so `total` and paging stay exact under them. Any \
                   other value is a 400 naming the parameter.\n\nA \
                   domain nobody registered is a 404, while filters that match \
                   nothing are an empty page: two states a client can tell \
                   apart.",
    params(("domain" = String, Path, description = "The registered domain."), ListQuery),
    responses(
        (
            status = 200,
            description = "The engine's page envelope, unchanged. Under \
                           `path`, its `total` is the folder's recursive \
                           count, not the tree's per-level one. A hit \
                           carries its engram's `recorded_at` as written, \
                           and none when the engram has no date.",
            body = Object,
            example = json!({
                "mode": "text",
                "total": 4,
                "page": 1,
                "limit": 10,
                "count": 1,
                "hits": [{
                    "domain": "eng",
                    "permalink": "alpha",
                    "title": "Alpha",
                    "snippet": "The first engram in this domain.",
                    "score": 1.0,
                    "engram_type": "engram",
                    "status": "stable",
                    "tags": ["eng"],
                    "recorded_at": "2026-01-31",
                    "kind": "engram"
                }]
            }),
        ),
        (
            status = 400,
            description = "The query string will not parse, or `sort` or \
                           `dir` names an order there is none of.",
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
    ),
)]
pub async fn list(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let scope = identity.scope();
    state.engine.require_domain(&domain, &scope).await?;
    let order = listing_order(query.sort.as_deref(), query.dir.as_deref())?;
    let value = state
        .engine
        .search_engrams_under(
            &SearchParams {
                // No text: the filters alone select, and the engine takes that
                // as the filter-only mode rather than as an empty search.
                query: None,
                domains: vec![domain],
                engram_type: query.engram_type,
                tags: csv(query.tags.as_deref()),
                status: query.status,
                after: query.after,
                page: query.page,
                limit: query.limit,
                ..SearchParams::default()
            },
            query.path.as_deref(),
            order,
            &scope,
        )
        .await?;
    Ok(Json(value))
}

/// The store order a listing's `sort` and `dir` name, or the 400 that names
/// the parameter at fault.
///
/// `recorded` runs newest first unless told otherwise and `path` runs A to
/// Z, so a client that names a sort and no direction gets the direction that
/// sort is read in.
fn listing_order(sort: Option<&str>, dir: Option<&str>) -> Result<SearchOrder, ApiError> {
    let by_recorded = match sort {
        None | Some("recorded") => true,
        Some("path") => false,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "`sort` must be `recorded` or `path`, not `{other}`"
            )));
        }
    };
    let descending = match dir {
        None => by_recorded,
        Some("asc") => false,
        Some("desc") => true,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "`dir` must be `asc` or `desc`, not `{other}`"
            )));
        }
    };
    Ok(match (by_recorded, descending) {
        (true, true) => SearchOrder::RecordedDesc,
        (true, false) => SearchOrder::RecordedAsc,
        (false, true) => SearchOrder::PathDesc,
        (false, false) => SearchOrder::PathAsc,
    })
}

/// `GET /domains/{domain}/engrams/{*permalink}` - one engram in full: its
/// frontmatter, its markdown as written and the references the engine resolves
/// around it.
///
/// The permalink is a wildcard segment because a permalink is a path: an engram
/// two folders down carries `notes/deep/gamma`, and a single segment would only
/// ever reach the ones at a domain's root.
///
/// The response carries an `ETag` of `"{checksum}-{version}"` over the
/// markdown, so a client knows which version it is holding. See [`etag`].
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/engrams/{permalink}",
    tag = "engrams",
    operation_id = "get_engram",
    summary = "One engram in full.",
    description = "Its frontmatter, its markdown as written and the references \
                   the engine resolves around it.\n\nThe response carries an \
                   `ETag` of `\"{checksum}-{version}\"`: the engine's own \
                   checksum plus this binary's own version, so a client knows \
                   which version it is holding and can say so when it later \
                   writes back - `If-Match` accepts either this full tag or \
                   the bare checksum. `If-None-Match` naming the current tag \
                   answers 304 with no body, and `Cache-Control: no-cache` on \
                   both the 200 and the 304 keeps a stored copy revalidating \
                   instead of going heuristically fresh, so a save elsewhere - \
                   or an upgrade that changed this JSON's own shape - is \
                   picked up on its next use.\n\nWhen the answer says \
                   `read_only: true` for this caller, the tag ends in `-ro` \
                   (`\"{checksum}-{version}-ro\"`), so a tag held by a \
                   reader who may not write never answers 304 to one who \
                   may. `If-Match` accepts the tag with or without it. The \
                   response carries `Vary: Cookie, Authorization`.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "permalink" = String,
            Path,
            description = "The engram permalink. A permalink is a path, so this \
                           segment may contain slashes: `notes/deep/gamma`.",
            example = "notes/deep/gamma",
        ),
        (
            "If-None-Match" = Option<String>,
            Header,
            description = "The quoted tag of a version already held: the \
                           bare checksum, or `\"{checksum}-{version}\"`. A \
                           match against the CURRENT tag answers 304 with \
                           no body.",
            example = "\"3f8a1c05e2-0.19.2\"",
        ),
        (
            "X-Crystalline-Opened" = Option<String>,
            Header,
            description = "`1` when a person opened this page, left out \
                           when a client only loads it again. It is read for \
                           the usage metrics and changes nothing about the \
                           answer.",
            example = "1",
        ),
    ),
    responses(
        (
            status = 200,
            description = "The engine's own read payload, unchanged.\n\nOn a \
                           domain that reviews changes a read answers the \
                           caller's own draft of the page where they hold one, \
                           and `draft` is true. At a path a draft share-link \
                           was minted on, the grantee's read answers the \
                           author's draft instead, with `draft` true and \
                           `draft_owner` naming them: a draft standing where \
                           the team's page stands must never be mistaken for \
                           that page, so a client shows whose work it is. Both \
                           keys are absent on every ordinary read. \
                           `draft_owner_display` is the draft owner's display \
                           name. `actor_display` maps an actor in the \
                           frontmatter's `generated.by` and `verified[].by` \
                           to the name a person reads: a person's actor \
                           (`human:<login>`) to the display name, an agent's \
                           (`<client>/<version>-for-<login>`) to the client \
                           without its version and who it works for, an agent \
                           of the loops (`...-for-agent:<name>`) to its \
                           display name. Each is absent when it would only \
                           repeat the name.",
            body = Object,
            headers(
                ("etag" = String, description = "The quoted \
                 `\"{checksum}-{version}\"` of the engram as read, the same \
                 checksum a later write compares an `expected_checksum` \
                 against."),
                ("cache-control" = String, description = "Always `no-cache`: \
                 store it, but revalidate before every use."),
                ("vary" = String, description = "Always `Cookie, \
                 Authorization`: the body depends on who reads it."),
            ),
            example = json!({
                "domain": "eng",
                "permalink": "alpha",
                "title": "Alpha",
                "type": "engram",
                "status": "stable",
                "path": "alpha.md",
                "url": "crystalline://eng/alpha",
                "web_url": "http://127.0.0.1:7411/d/eng/e/alpha",
                "content": "---\ntitle: Alpha\n---\n\nThe first engram.\n",
                "checksum": "3f8a1c05e2",
                "frontmatter": { "title": "Alpha", "permalink": "alpha" },
                "observations": [],
                "relations": [],
                "links": []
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
            description = "No such domain or engram.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn detail(
    State(state): State<RestState>,
    identity: Identity,
    headers: HeaderMap,
    ApiPath((domain, permalink)): ApiPath<(String, String)>,
) -> Result<Response, ApiError> {
    let value = state
        .engine
        .read_engram_stored(
            &ReadParams {
                identifier: permalink,
                domain: Some(domain),
                // The draft-link routes are this surface's way into a granted
                // draft: they redeem and join through the session cookie, so a
                // share-link never rides a REST read. The stored read for the
                // same reason its checksum is an ETag: see
                // `Engine::read_engram_stored`.
                share_link: None,
                include_images: None,
            },
            &identity.scope(),
        )
        .await?;
    // The page this request's own origin opens the engram at, attached before
    // the checksum is read because that read borrows the value. The ETag is
    // unaffected either way: `etag` names the payload's own `checksum` rather
    // than hashing the body, so two callers at different origins share a
    // validator for the same engram, which `no-cache` and the per-session
    // auth make harmless.
    let mut value = value;
    super::display_names::enrich_engram(&state.auth, &mut value).await;
    if super::domains::reads_only(&identity) {
        value["read_only"] = serde_json::json!(true);
    }
    crate::web_url::attach_engram_url(&mut value, &state.engine.request_web_base(&headers));
    // This caller's own tag: a read-only answer carries the `-ro` suffix, so
    // a tag cached by a reader who may not write never answers 304 to one
    // who may, and the other way round.
    if if_none_match_matches(&headers, &engram_tag(&value)?) {
        // The validator and `Cache-Control`, no body: the shape is stated
        // once, on `if_none_match_matches`.
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (ETAG, etag(&value)?),
                (CACHE_CONTROL, HeaderValue::from_static(REVALIDATE)),
                (VARY, HeaderValue::from_static(VARY_BY_CALLER)),
            ],
        )
            .into_response());
    }
    let etag = etag(&value)?;
    let mut resp = Json(value).into_response();
    resp.headers_mut().insert(ETAG, etag);
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(REVALIDATE));
    resp.headers_mut()
        .insert(VARY, HeaderValue::from_static(VARY_BY_CALLER));
    Ok(resp)
}

/// The engram read's body depends on who asks (its `read_only` mark), so a
/// shared cache must key it by the request's credentials too.
const VARY_BY_CALLER: &str = "Cookie, Authorization";

/// The suffix a read-only answer's tag carries after the version. A write's
/// `If-Match` keeps only the checksum before the first `-` (see
/// [`super::if_match`]), so a tag with or without it is the same precondition.
const READ_ONLY_TAG_SUFFIX: &str = "-ro";

/// The query string `GET /domains/{domain}/inbound/{*permalink}` takes: which
/// references to keep, and which page of them to answer with.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboundQueryParams {
    /// Case-insensitive substring the referencing engram's title or path must
    /// contain. Absent or empty selects every reference.
    #[serde(default)]
    #[param(example = "beta")]
    q: Option<String>,
    /// Keep only references carrying this relation type. `links_to` selects
    /// prose wikilinks.
    #[serde(default)]
    #[param(example = "relates_to")]
    rel: Option<String>,
    /// One-based page number. Defaults to 1.
    #[serde(default)]
    #[param(example = 1)]
    page: Option<usize>,
    /// Page size. Defaults to 10.
    #[serde(default)]
    #[param(example = 10)]
    limit: Option<usize>,
}

/// `GET /domains/{domain}/inbound/{*permalink}` - what points at one engram,
/// paged, searchable and counted by relation.
///
/// The detail payload above carries an exact `inbound.count` and five sample
/// references, which is the whole story for most engrams and none of it for the
/// ones a hundred engrams point at. This route is that case: `types` is the
/// per-relation summary a client draws chips from, and each chip's own page is
/// one request with `rel` set. Neither ever loads the set.
///
/// Not a sub-path of `/engrams/{*permalink}`, which is a terminal wildcard
/// nothing may follow, so the permalink rides at the end here instead - the same
/// shape the collab upgrade route takes for the same reason.
///
/// A pure read: viewer is enough, and it stays served on a read-only instance.
/// An unknown domain or permalink is a 404, so an engram retired out from under
/// an open page is told plainly rather than answered with an empty panel.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/inbound/{permalink}",
    tag = "engrams",
    operation_id = "get_inbound_references",
    summary = "What points at one engram, paged and searchable.",
    description = "The browsing view of the detail payload's inbound block: the \
                   same references, counted by relation type and answered a \
                   page at a time.\n\n`types` is the summary of every reference \
                   pointing here, most-used first, and it deliberately ignores \
                   `q` and `rel` - it is the map a client filters *with*, so it \
                   does not change shape as the filters are used. `total` is \
                   exact under both filters. `rel` names a relation type, with \
                   `links_to` for prose wikilinks. Hits are ordered by title, \
                   then permalink, so paging is stable.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "permalink" = String,
            Path,
            description = "The engram permalink. A permalink is a path, so this \
                           segment may contain slashes: `notes/deep/gamma`.",
            example = "notes/deep/gamma",
        ),
        InboundQueryParams,
    ),
    responses(
        (
            status = 200,
            description = "One page of references, with the unfiltered \
                           per-relation summary.",
            body = Object,
            example = json!({
                "total": 2,
                "page": 1,
                "limit": 10,
                "count": 2,
                "types": [
                    { "rel": "relates_to", "count": 1 },
                    { "rel": "links_to", "count": 1 }
                ],
                "hits": [
                    {
                        "domain": "eng",
                        "permalink": "notes/beta",
                        "title": "Beta",
                        "path": "notes/beta.md",
                        "status": "stable",
                        "rel": "relates_to"
                    },
                    {
                        "domain": "eng",
                        "permalink": "notes/deep/gamma",
                        "title": "Gamma",
                        "path": "notes/deep/gamma.md",
                        "status": "stable",
                        "rel": "links_to"
                    }
                ]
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
            description = "No such domain or engram.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn inbound(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, permalink)): ApiPath<(String, String)>,
    ApiQuery(query): ApiQuery<InboundQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let value = state
        .engine
        .inbound_references(
            &ReadParams {
                identifier: permalink,
                domain: Some(domain),
                // The draft-link routes are this surface's way into a granted
                // draft: they redeem and join through the session cookie, so a
                // share-link never rides a REST read. The stored read for the
                // same reason its checksum is an ETag: see
                // `Engine::read_engram_stored`.
                share_link: None,
                include_images: None,
            },
            query.q.as_deref(),
            query.rel.as_deref(),
            query.page,
            query.limit,
            &identity.scope(),
        )
        .await?;
    Ok(Json(value))
}

/// What `POST /domains/{domain}/engrams` takes: the create form's fields, fed
/// to the engine's write verb unchanged.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(description = "A new engram. The engine builds the frontmatter from \
                        these fields and slugifies the title into the filename \
                        and permalink, so the body carries markdown only.")]
pub struct CreateEngramBody {
    /// The engram title. Slugified into the filename and permalink.
    #[schema(example = "Alpha")]
    title: String,
    /// The markdown body (no frontmatter: creation builds it).
    #[schema(example = "# Alpha\n\nA rule about alpha.\n")]
    content: String,
    /// A domain-relative subfolder. Defaults to the root.
    #[serde(default)]
    #[schema(example = "notes")]
    folder: Option<String>,
    /// The engram `type`. Defaults to `engram`. Free form; recommended values
    /// are guidance.
    #[serde(rename = "type", default)]
    #[schema(example = "decision")]
    engram_type: Option<String>,
    /// Lifecycle `status`. Defaults to `stable`. Free form.
    #[serde(default)]
    status: Option<String>,
    /// Tags, lowercase-with-hyphens.
    #[serde(default)]
    tags: Vec<String>,
    /// Extra frontmatter keys (valid_from, valid_to, salience, ...), passed to
    /// the engine's metadata contract unchanged.
    #[serde(default)]
    metadata: Option<serde_json::Value>,
}

/// What `PUT /domains/{domain}/engrams/{permalink}` takes: the complete file
/// text, frontmatter included, written verbatim apart from line endings.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(description = "The complete file text, frontmatter included. It is \
                        written verbatim apart from line endings, which are \
                        stored as LF: nothing here rebuilds the frontmatter \
                        or stamps provenance, so what a client reads back is \
                        what its author typed.")]
pub struct SaveEngramBody {
    /// The full markdown text as the editor holds it.
    #[schema(example = "---\ntitle: Alpha\npermalink: alpha\n---\n\nA sharper rule.\n")]
    content: String,
}

/// What `POST /domains/{domain}/retire` takes: guided retirement of one
/// engram. The permalink rides in the body rather than the path, because a
/// permalink is a path of its own and the engram route's wildcard cannot be
/// followed by an action segment - `/engrams/{*permalink}/retire` would eat
/// `retire` as part of the permalink instead of routing to this handler.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(description = "Guided retirement of one engram: a `status` from a \
                        fixed set, an optional close-out date, and, for \
                        `superseded`, the successor that wires the \
                        reciprocal relation pair.")]
pub struct RetireBody {
    /// The engram to retire, by permalink.
    #[schema(example = "notes/beta")]
    permalink: String,
    /// The retirement status: deprecated, superseded or archived.
    #[schema(example = "superseded")]
    status: String,
    /// The successor's permalink, wiring superseded_by / supersedes. Required
    /// for superseded, refused otherwise.
    #[serde(default)]
    successor: Option<String>,
    /// The date validity ends, plain ISO (YYYY-MM-DD). Absent means unknown.
    #[serde(default)]
    valid_to: Option<String>,
}

/// What `POST /domains/{domain}/move` takes: the engram to move, by
/// permalink, and where it goes. The permalink rides in the body for the same
/// reason [`RetireBody`]'s does.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(description = "Move an engram to a new path, a new permalink or \
                        into another registered domain. Every reference to \
                        it that the caller can see follows it to the new \
                        address.")]
pub struct MoveBody {
    /// The engram to move, by permalink.
    #[schema(example = "notes/beta")]
    permalink: String,
    /// The new domain-relative path, with or without `.md`. The engram's own
    /// current path renames only its permalink.
    #[schema(example = "guides/beta")]
    destination: String,
    /// Move into another registered domain. Bare links from the domain it
    /// leaves gain the domain prefix.
    #[serde(default)]
    destination_domain: Option<String>,
    /// The permalink the engram answers to after the move. Omitted, it
    /// follows the move when it was in step with the old path and stays when
    /// it was a custom one; `path` derives it from the destination path,
    /// `keep` keeps the current one, and any other value is that permalink.
    /// Named `new_permalink` because `permalink` already names the engram
    /// being moved.
    #[serde(default)]
    #[schema(example = "path")]
    new_permalink: Option<String>,
}

/// `POST /domains/{domain}/engrams` - create an engram from a title and a
/// markdown body, answering 201 with the detail read of what landed.
///
/// The engine builds the frontmatter and slugifies the title into the filename
/// and permalink, exactly as the MCP write tool does, and the account behind
/// the request is named in the engram's `generated.by` as `human:<name>` - so a
/// domain records who taught it what, whether that was a person through this
/// API or an agent through MCP.
///
/// The answer is the detail read rather than the write verb's own receipt, so
/// a client that has just created an engram holds the same payload the detail
/// route serves, `ETag` included, and can go straight to editing it without a
/// second round trip. One thing rides beside it: when the neighbours probe
/// found engrams close in meaning to what just landed, the `similar` list and
/// its `guidance` string are copied off the receipt onto the answer, so a
/// create is also the search the author did not run. A title that slugifies
/// into something its author would not expect back carries `notices` beside
/// them, and a create that started a new folder next to a sibling folder with
/// a close name carries `close_folders` and `folder_guidance`, as the MCP
/// write receipt does. Every one of those keys is absent when there is nothing
/// to say.
///
/// A permalink already taken is the engine's `Conflict`, answered 409: this
/// route never overwrites, so a client that means to replace something saves it
/// through the PUT with the token it read.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/engrams",
    tag = "engrams",
    operation_id = "create_engram",
    summary = "Create an engram from a title and a markdown body.",
    description = "The engine builds the frontmatter and slugifies the title \
                   into the filename and permalink, and the account behind the \
                   request is named in the engram's `generated.by`.\n\nThe \
                   answer is the detail read of what landed, `ETag` included, \
                   so a client can go straight to editing it. This route never \
                   overwrites: a permalink already taken is a 409, and \
                   replacing an engram is what the PUT is for.",
    params(("domain" = String, Path, description = "The registered domain.")),
    request_body = CreateEngramBody,
    responses(
        (
            status = 201,
            description = "The engine's own read payload for the new engram, \
                           plus - when the `capture.similar` advisory found \
                           neighbours - a `similar` list of up to three \
                           engrams {domain, permalink, title, status, type} \
                           and a `guidance` string. A title that will not read \
                           back the way it was written - one holding a `/`, \
                           which lands the engram nested, or a `:`, which a \
                           link reads as a domain prefix - also carries a \
                           `notices` list of sentences naming what happened \
                           and what to write instead. A create that started a \
                           new folder next to sibling folders with a close name \
                           (atlas beside atlas-work, note beside notes) \
                           carries `close_folders`, up to three \
                           {folder, engrams}, and a `folder_guidance` string.",
            body = Object,
            headers(("etag" = String, description = "The quoted \
                     `\"{checksum}-{version}\"` of the engram as written, \
                     the token a later save carries in `If-Match`.")),
        ),
        (
            status = 400,
            description = "The body is not JSON.",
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
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled account.",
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
            status = 409,
            description = "That permalink is already taken in this domain, or \
                           an overwrite lands on an engram only the previous \
                           host of a host move has (the detail names the \
                           remedy).",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 413,
            description = "The body is over the 10 MiB limit this API accepts.",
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
            description = "The body is JSON but not an engram, the title does \
                           not slugify to a permalink, the metadata breaks the \
                           frontmatter contract, or the target is one of the \
                           reserved OKF names (`index.md`, `log.md`).",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn create(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<CreateEngramBody>,
) -> Result<Response, ApiError> {
    // Never a manager's write over the capped gate, even onto the MANIFEST:
    // this route never overwrites, so it never writes the MANIFEST in place
    // (`Engine::writes_manifest_as_manager`).
    let caller = require_domain_write(&state, &identity, &domain).await?;
    // The provenance the engram records. `human:` rather than a bare name so
    // `generated.by` says what kind of author this was: an MCP client writes
    // its own `clientname/version` there, and the two must not be mistaken for
    // one another when a domain is read back years later.
    let actor = format!("human:{}", caller.name());
    // A reserved target (`index.md`, `log.md`) is refused inside
    // `write_engram_as`, which owns the title-to-filename slugification and so
    // is the only place that knows what would actually be written. Repeating
    // the check here would mean repeating that derivation, which is the kind of
    // second copy that drifts.
    // Bound rather than passed inline: the neighbours probe below reads the
    // title and the body back out of it, and borrows them, so the params have
    // to outlive the write that consumed them.
    let params = WriteParams {
        path: None,
        base64: None,
        domain: domain.clone(),
        title: body.title,
        content: Some(body.content),
        folder: body.folder,
        engram_type: body.engram_type,
        tags: body.tags,
        status: body.status,
        metadata: body.metadata,
        // Never from this route: replacing an engram goes through the PUT,
        // which demands the token of the version being replaced.
        overwrite: false,
        // Nor from this one: a browser inside somebody's draft holds a join
        // key and sends that, through the routes that take one.
        share_link: None,
        model: None,
        // A create replaces nothing, so it has nothing to guard; the PUT
        // carries the token of the version it replaces.
        expected_checksum: None,
    };
    let mut written = state
        .engine
        .write_engram_as(&params, Some(&actor), &identity.scope())
        .await
        // The engine reports a taken permalink as a conflict, which this
        // surface answers 409 rather than the 422 its generic classification
        // gives: nothing about the request can be corrected to make it
        // succeed - the engram is already there - and a client branches on
        // that difference to offer opening the existing one instead. The match
        // is on the variant rather than on the message: a collision is the only
        // way this verb conflicts, whichever layer noticed it.
        .map_err(|e| match e {
            EngineError::Conflict(message) => ApiError::conflict(message),
            other => other.into(),
        })?;
    // A human just taught this domain something, so the domain owes a
    // consolidation sweep. The three authoring routes (this one, the PUT save
    // and retire) mark it; the archive import route deliberately does not, as
    // restoring a backup is administration rather than authoring and would put
    // a whole domain on the queue for work nobody did.
    crate::maintenance::record_pending(&domain);
    // What the author already knows about this topic, asked for after the write
    // has landed and released the store lock rather than inside the engine
    // verb: the probe takes that lock again and it is not reentrant. It never
    // fails and never delays the answer past its own two-second ceiling; a
    // probe that finds nothing leaves the receipt untouched.
    //
    // The close-folder hint rides beside it, run at the same time so the
    // answer waits for the slower of the two rather than both: a create that
    // started a folder next to a sibling with a close name says so, exactly as
    // the MCP write receipt does.
    let scope = identity.scope();
    // The probe reads the body the write stored, so a frontmatter block the
    // content opened with is not part of its text.
    let merged = params.with_content_frontmatter_merged();
    let folders = crate::engine::Engine::close_folder_probe(&written);
    let ((), close) = tokio::join!(
        state
            .engine
            .attach_similar(&mut written, SimilarProbe::for_write(&merged), &scope),
        state.engine.close_folders_for(folders.as_ref(), &scope),
    );
    crate::engine::Engine::attach_close_folders(&mut written, &close);
    let permalink = written["permalink"]
        .as_str()
        .ok_or_else(|| ApiError::internal("the write did not report a permalink to read back"))?
        .to_string();
    detail_response(
        &state,
        &domain,
        &permalink,
        StatusCode::CREATED,
        &scope,
        Some(&written),
    )
    .await
}

/// `PUT /domains/{domain}/engrams/{*permalink}` - save an engram's complete
/// markdown text, guarded by the `If-Match` token of the version being
/// replaced.
///
/// The text lands verbatim: nothing rebuilds the frontmatter and nothing stamps
/// provenance, so a client that saves what it read writes back byte-identical
/// bytes. That is the editor's fidelity contract, and it is why this is a PUT
/// of the whole document rather than a patch of its parts.
///
/// The three answers a client has to handle:
///
/// - **428** when no `If-Match` arrived. The token comes from the detail read.
/// - **412** when the token no longer matches, carrying the version the server
///   holds now (`current_etag`, `current_content`) so a client can show a merge
///   view instead of asking its author to retype the edit.
/// - **200** with the detail read of what landed and its new `ETag`, carrying
///   the same `similar` and `guidance` keys a create does when the neighbours
///   probe found anything.
///
/// One consequence of writing the text verbatim is worth knowing: an author who
/// edits the `permalink` in the frontmatter moves the engram's address, since
/// the index takes the permalink from the file. Rewriting the caller's
/// frontmatter to keep the URL and the document in step is deliberately not
/// done - an editor that saved something other than what its author typed would
/// be the worse surprise - so the save follows the engram instead: the engine's
/// receipt names the permalink the engram answers to *after* the write, and the
/// detail read in the answer is taken at that address. A rename therefore
/// answers 200 with the engram at its new permalink, and the `ETag` in that
/// answer is the token for the next save of it.
#[utoipa::path(
    put,
    path = "/api/v1/domains/{domain}/engrams/{permalink}",
    tag = "engrams",
    operation_id = "save_engram",
    summary = "Save an engram's complete markdown text.",
    description = "The text lands verbatim, frontmatter included, apart \
                   from line endings, which are stored as LF: nothing rebuilds \
                   it and nothing stamps provenance, so a client that saves \
                   what it read writes back the bytes it read.\n\nThe \
                   write is guarded by `If-Match`, whose token is the `ETag` of \
                   the detail read it is based on: a save that arrives without \
                   one is answered 428, and one whose token is stale is \
                   answered 412 carrying the version the server holds now, so a \
                   client can merge rather than lose the edit.\n\nEditing the \
                   `permalink` in the frontmatter moves the engram's address, \
                   since the index takes the permalink from the file. Such a \
                   save is answered 200 with the engram read at its new \
                   address, so a client can follow the move rather than lose \
                   track of what it just wrote.\n\nOn a domain that reviews \
                   changes the save lands in the caller's own private draft \
                   and the folder the team reads does not move. A save made \
                   from inside somebody else's draft - `X-Crystalline-Join` \
                   naming a live join this session opened through a \
                   share-link - lands in THAT person's draft instead, and is \
                   answered with the draft itself rather than with a detail \
                   read: the same body `POST /draft-links/accept` returns \
                   (`domain`, `path`, `owner`, `permalink`, `editable`, \
                   `reason`, `content`, `checksum`, `join_key`, `joined`), \
                   because the caller's ordinary view does not carry the \
                   owner's draft and a read-back would answer 404 for a write \
                   that landed.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "permalink" = String,
            Path,
            description = "The engram permalink. A permalink is a path, so this \
                           segment may contain slashes: `notes/deep/gamma`.",
            example = "notes/deep/gamma",
        ),
        (
            "If-Match" = String,
            Header,
            description = "The quoted `ETag` of the version being replaced, \
                           from the detail read: the bare checksum or \
                           `\"{checksum}-{version}\"`, either way compared \
                           by checksum only.",
            example = "\"3f8a1c05e2-0.19.2\"",
        ),
        (
            "X-Crystalline-Join" = Option<String>,
            Header,
            description = "The key of a live join this session opened on a \
                           draft share-link (`POST /draft-links/join`). \
                           Present only while working inside somebody else's \
                           draft: it routes the save into that person's draft \
                           and changes the reply to the accepted-draft body. \
                           A key naming no live join of this account's is \
                           refused 403 and nothing is written.",
        ),
    ),
    request_body = SaveEngramBody,
    responses(
        (
            status = 200,
            description = "The engine's own read payload for the saved engram, \
                           plus - when the `capture.similar` advisory found \
                           neighbours - a `similar` list of up to three \
                           engrams {domain, permalink, title, status, type} \
                           and a `guidance` string. A save routed by \
                           `X-Crystalline-Join` answers the accepted-draft \
                           body instead, with `joined` carrying the sentence \
                           naming whose draft it landed in.",
            body = Object,
            headers(("etag" = String, description = "The quoted \
                     `\"{checksum}-{version}\"` of the engram as saved, the \
                     token the next save carries.")),
        ),
        (
            status = 400,
            description = "The body is not JSON, or `If-Match` carries more \
                           than one entity tag: this surface expects exactly \
                           one strong checksum, not a comma-separated list.",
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
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled \
                           account. A read-only instance answers this ahead of \
                           the precondition check, so it is never 428. A \
                           presented `X-Crystalline-Join` that names no live \
                           join of this account's is answered here too: the \
                           draft was left, the link ran out or was taken back, \
                           or the draft was folded, discarded or renamed, and \
                           nothing of the caller's was written.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain or engram, or the engram is indexed \
                           but its file is not on this machine.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 412,
            description = "The `If-Match` token is stale. The body carries the \
                           version the server holds now, so a client can merge.",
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
            description = "The document is not an engram (unparseable, or no \
                           frontmatter block), the `If-Match` is a wildcard or \
                           a weak validator, or the target is one of the \
                           reserved OKF names (`index.md`, `log.md`). Also the \
                           teaching refusals a domain that reviews changes \
                           gives: a save at a path where a share-link shows \
                           somebody else's draft, which says to join that \
                           draft or to draft your own copy, and a caller with \
                           no account of their own, which has no draft to \
                           write into.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 428,
            description = "No `If-Match` arrived. The token comes from the \
                           detail read.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn save(
    State(state): State<RestState>,
    identity: Identity,
    headers: HeaderMap,
    ApiPath((domain, permalink)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<SaveEngramBody>,
) -> Result<Response, ApiError> {
    let target = crate::engine::ManifestTarget::Engram(&permalink);
    let (_, admitted) = require_domain_write_at(&state, &identity, &domain, target).await?;
    // Before the If-Match parse, not after: an instance that refuses writes
    // refuses them whatever headers arrive, so this answers 403 rather than
    // sending a client off to fetch a token for a write that can never land.
    // The engine refuses too, but only once `if_match` has already answered.
    crate::refuse_read_only(&state)?;
    // The reserved OKF names are generated or reserved rather than authored, so
    // they are refused here as well as inside the engine: this catches the URL
    // shape without a database round trip, and the engine catches whatever
    // resolves to a reserved path by any other route.
    if crystalline_core::is_reserved_path(&format!("{permalink}.md")) {
        return Err(ApiError::unprocessable(format!(
            "'{permalink}' is a reserved OKF name: index.md is generated from \
             its folder and log.md is reserved beside it, so neither is an \
             engram this API writes"
        )));
    }
    let token = if_match(&headers)?;
    // Bound rather than passed inline: the neighbours probe below is over the
    // document that landed, and it borrows that text rather than copying it, so
    // the params have to outlive the save.
    let params = SaveParams {
        domain: domain.clone(),
        identifier: permalink.clone(),
        content: body.content,
        expected_checksum: token,
    };
    let scope = identity.scope();
    // The join this session may be holding, which is what routes the save into
    // somebody else's draft rather than into this caller's own. `None` for
    // every ordinary save, which is nearly all of them; see
    // `super::draft_links::join_of` and `crate::join`.
    let join = super::draft_links::join_of(&state, &identity, &headers)?;
    // A save the manager fallback admitted is held to the MANIFEST the
    // engine resolves (`crate::engine::Engine::writes_manifest_as_manager`).
    match crystalline_engine::manager_write::admitted(
        admitted,
        state
            .engine
            .save_engram_joined(&params, &scope, join.as_ref()),
    )
    .await
    {
        // Read back from the receipt rather than reusing the URL's permalink:
        // the text landed verbatim, so an author who edited the `permalink`
        // line has moved the address, and the detail read has to follow it or
        // answer 404 for a write that succeeded.
        Ok(mut receipt) => {
            crate::maintenance::record_pending(&domain);
            // A save made INSIDE somebody else's draft answers the draft
            // itself rather than a detail read, and it has to: the read-back
            // below is made as the CALLER, whose ordinary view deliberately
            // does not carry the owner's draft, so it would answer 404 for a
            // write that landed. The shape is the one
            // `POST /draft-links/accept` answers, which is what the screen
            // that opened the granted draft already speaks - and `body =
            // Object` on this route is what lets it, rather than a second
            // response type nobody asked for.
            //
            // The neighbours advisory is skipped here for the same reason it
            // is not on the accept route: it is a search made as the caller,
            // and a caller who was handed one page to edit is not asking what
            // else in the domain is near it.
            if let Some(join) = join.as_ref().filter(|_| receipt.get("joined").is_some()) {
                let checksum = receipt["checksum"].as_str().unwrap_or_default().to_string();
                let body = serde_json::json!({
                    "domain": domain,
                    "path": join.path,
                    "owner": join.owner,
                    "permalink": receipt["permalink"],
                    "editable": true,
                    "reason": Value::Null,
                    "content": params.content,
                    "checksum": checksum,
                    "join_key": Value::Null,
                    "joined": receipt["joined"],
                });
                let mut body = body;
                if let Some(display) = super::display_names::one(&state.auth, &join.owner).await {
                    body["owner_display"] = Value::String(display);
                }
                let mut resp = (StatusCode::OK, Json(body)).into_response();
                // Versioned the same way the detail route's own ETag is: this
                // is still a save of an engram, and a header that meant
                // different things depending on which branch of this handler
                // answered would defeat the point of one contract for it.
                if let Ok(tag) =
                    axum::http::HeaderValue::from_str(&format!("\"{}\"", versioned_etag(&checksum)))
                {
                    resp.headers_mut().insert(ETAG, tag);
                }
                return Ok(resp);
            }
            // Same contract as the create above: asked after the write, off the
            // saved document (the frontmatter is stripped before it is probed),
            // bounded, and silent when it finds nothing.
            state
                .engine
                .attach_similar(
                    &mut receipt,
                    SimilarProbe::Markdown {
                        text: &params.content,
                    },
                    &scope,
                )
                .await;
            let moved = receipt["permalink"]
                .as_str()
                .ok_or_else(|| {
                    ApiError::internal("the save did not report a permalink to read back")
                })?
                .to_string();
            detail_response(
                &state,
                &domain,
                &moved,
                StatusCode::OK,
                &scope,
                Some(&receipt),
            )
            .await
        }
        // The one conflict this route translates rather than propagates. Keyed
        // on the prefix `stale_edit_message` owns, which is the seam both
        // storage kinds speak: a file domain compares in the engine and a
        // virtual one in the database's compare-and-swap, and each reports the
        // same sentence. Any other conflict is somebody else's rule and keeps
        // its own status.
        Err(EngineError::Conflict(message)) if message.starts_with(STALE_EDIT) => {
            let current = state
                .engine
                .read_engram_stored(
                    &ReadParams {
                        identifier: permalink,
                        domain: Some(domain),
                        // The draft-link routes are this surface's way into a
                        // granted draft: they redeem and join through the
                        // session cookie, so a share-link never rides a REST
                        // read. The stored read for the same reason its
                        // checksum is an ETag: see
                        // `Engine::read_engram_stored`.
                        share_link: None,
                        include_images: None,
                    },
                    &scope,
                )
                .await?;
            let checksum = current["checksum"].as_str().ok_or_else(|| {
                ApiError::internal("the engram read carried no checksum to version it by")
            })?;
            let content = current["content"].as_str().unwrap_or_default().to_string();
            Ok(precondition_failed(
                message,
                &versioned_etag(checksum),
                content,
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// `POST /domains/{domain}/retire` - guided retirement of one engram: set a
/// retirement `status`, optionally close out `valid_to`, and, for
/// `superseded`, wire the supersede pair as body relations.
///
/// No `If-Match` here: this is a guided edit rather than a full-document
/// replace, the same reason the MCP verb behind it takes none, so nothing on
/// this route depends on a version the caller read first.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/retire",
    tag = "engrams",
    operation_id = "retire_engram",
    summary = "Guided retirement of one engram.",
    description = "Sets a retirement `status` (deprecated, superseded or \
                   archived), optionally closes out `valid_to`, and for \
                   `superseded` wires the reciprocal `superseded_by` / \
                   `supersedes` relation pair so verify's T005 and the \
                   evolve sweep see a live pair rather than a dangling one.\n\n\
                   The permalink rides in the body rather than the path: a \
                   permalink is a path of its own and the engram route's \
                   wildcard cannot be followed by an action segment.",
    params(("domain" = String, Path, description = "The registered domain.")),
    request_body = RetireBody,
    responses(
        (
            status = 200,
            description = "The retirement receipt: domain, permalink, the \
                           status now set and the resolved successor \
                           permalink, if any.",
            body = Object,
            example = json!({
                "domain": "eng",
                "permalink": "alpha",
                "status": "superseded",
                "successor": "beta"
            }),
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
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, engram, or - when status is \
                           superseded - successor.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "A conflict the engine's retirement rule raises, \
                           answered 409 like the collision this API's other \
                           writes raise. Reserved for classification parity \
                           with create and move; guided retirement raises no \
                           conflict from any input this route accepts today.",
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
            description = "The status is not deprecated, superseded or \
                           archived; a successor is missing for superseded or \
                           given for another status; the successor resolves \
                           to the same engram being retired; or valid_to is \
                           not a plain ISO date.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn retire(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<RetireBody>,
) -> Result<Json<Value>, ApiError> {
    // This domain is the only one a retirement can touch: the successor it
    // wires is held to it by `Engine::resolve_in`, which refuses an absolute
    // identifier naming another domain. Without that rule the domain here
    // would be a hint the body could override, and the gate would be gating
    // the wrong name.
    let caller = require_domain_write(&state, &identity, &domain).await?;
    let value = state
        .engine
        .retire_engram_as(
            &RetireParams {
                domain: domain.clone(),
                identifier: body.permalink,
                status: body.status,
                successor: body.successor,
                valid_to: body.valid_to,
            },
            Some(&format!("human:{}", caller.name())),
            &identity.scope(),
        )
        .await
        // Classified 409 like `create`'s collision, for parity across this
        // API's write endpoints even though this verb raises no conflict
        // today; see the 409 response doc above.
        .map_err(|e| match e {
            EngineError::Conflict(message) => ApiError::conflict(message),
            other => other.into(),
        })?;
    crate::maintenance::record_pending(&domain);
    Ok(Json(value))
}

/// `POST /domains/{domain}/move` - move an engram to a new path, or into
/// another registered domain.
///
/// Named `move_action` because `move` is a keyword; the operation id served
/// to clients stays `move_engram`, matching the engine verb behind it.
///
/// No `If-Match` here, for the same reason [`retire`] takes none: this
/// carries content between two truths rather than replacing a version the
/// caller read.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/move",
    tag = "engrams",
    operation_id = "move_engram",
    summary = "Move an engram to a new path, a new permalink or another domain.",
    description = "A same-domain move is a rename; a cross-domain move reads \
                   the source content and re-indexes it into the \
                   destination's source. A move is a refactoring: whenever \
                   the engram's address changes (domain, permalink or both), \
                   every reference to it in a domain the caller can see - \
                   wikilinks, relations and `crystalline://` URLs - is \
                   rewritten to the new address. A destination equal to the \
                   engram's own path with a `new_permalink` renames the \
                   permalink in place.\n\nThe permalink rides in the body \
                   for the same reason `RetireBody`'s does: the engram \
                   route's wildcard cannot be followed by an action segment.",
    params(("domain" = String, Path, description = "The engram's current domain.")),
    request_body = MoveBody,
    responses(
        (
            status = 200,
            description = "The move receipt: where the engram came from, \
                           where it landed, whether the move crossed domains \
                           and which references followed it.\n\n\
                           `to.permalink` is the address the engram answers \
                           to after the move, which is not always the one it \
                           went in with: a permalink in step with the path \
                           follows the file, and `new_permalink` can ask for \
                           another.\n\n\
                           `links_rewritten` counts the engrams whose \
                           references were rewritten, \
                           `references_rewritten` the references inside \
                           them, and `rewritten` names those engrams by \
                           domain and permalink. An entry with `landed: \
                           \"live\"` went into a page somebody has open in \
                           the editor, whose save writes it.\n\n\
                           `attachment_warnings` lists the attachments the \
                           move could not carry, one sentence each and empty \
                           when everything travelled; those files stay whole \
                           in the source domain.\n\n\
                           `links_failed`, `[{ domain, path, reason }]`, \
                           appears only when an engram that links the moved \
                           one could not be rewritten after the move; the \
                           move itself has landed.",
            body = Object,
            example = json!({
                "from": { "domain": "eng", "permalink": "beta", "path": "beta.md" },
                "to": { "domain": "eng", "permalink": "guides/beta", "path": "guides/beta.md" },
                "cross_domain": false,
                "links_rewritten": 1,
                "references_rewritten": 2,
                "rewritten": [{ "domain": "eng", "permalink": "alpha", "path": "alpha.md" }],
                "attachment_warnings": []
            }),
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
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain or engram.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The destination already exists in the target \
                           domain or is an engram only the previous host of a \
                           host move has, another engram there already \
                           answers to the new permalink, or the engram is open \
                           in the editor and its address would change under \
                           it.",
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
            description = "The destination path is empty, or resolves to one \
                           of the reserved OKF names (`index.md`, `log.md`), \
                           `new_permalink` is not a permalink, or the move \
                           would change neither the path nor the permalink.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn move_action(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<MoveBody>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_domain_write(&state, &identity, &domain).await?;
    // Both ends, because a move writes at both: it takes an engram out of the
    // source and puts it into the destination, and a caller who may write only
    // one of the two could otherwise carry knowledge out of a private domain
    // into a shared one, or into a domain they were never invited to. A
    // destination the caller may not see answers the same 404 the source
    // would - the destination is named in the body rather than the path, but
    // it is a domain name either way, and naming one is not a way to learn
    // that it exists.
    //
    // Read exactly as the engine reads it, untrimmed: a gate that trimmed
    // what the verb does not would be gating a different string from the one
    // that gets written to.
    if let Some(destination) = body
        .destination_domain
        .as_deref()
        .filter(|d| !d.is_empty() && *d != domain)
    {
        require_domain_write(&state, &identity, destination).await?;
    }
    let value = state
        .engine
        .move_engram_as(
            &MoveParams {
                identifier: body.permalink,
                domain,
                destination: body.destination,
                destination_domain: body.destination_domain,
                permalink: body.new_permalink,
                update_links: None,
            },
            Some(&format!("human:{}", caller.name())),
            &identity.scope(),
        )
        .await
        // The collisions this verb can hit: a destination path already taken,
        // a permalink another engram already answers to, or an engram open in
        // the editor. Answered 409 rather than the generic 422 caller-error
        // class, same reasoning as `create`'s own translation.
        .map_err(|e| match e {
            EngineError::Conflict(message) => ApiError::conflict(message),
            other => other.into(),
        })?;
    Ok(Json(value))
}

/// What `POST /validate` takes: the document a save would write, checked
/// without writing.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[schema(description = "The document a save would write, checked without \
                        writing. Lives beside the engram routes because what \
                        it validates is engram markdown, not because it is \
                        scoped to a domain the way the other write routes are.")]
pub struct ValidateBody {
    /// The full markdown text, frontmatter included.
    #[schema(example = "---\ntitle: Alpha\n---\n\nA rule about alpha.\n")]
    content: String,
    /// The domain the document belongs (or will belong) to. Names the scan
    /// root in findings; defaults to "draft".
    #[serde(default)]
    #[schema(example = "eng")]
    domain: Option<String>,
    /// The domain-relative path the document sits (or will sit) at. Defaults
    /// to "draft.md".
    #[serde(default)]
    #[schema(example = "alpha.md")]
    path: Option<String>,
}

/// One finding, and the envelope: the same fields the verify report carries.
///
/// Shared rather than validation-local: the archive preview reports the same
/// findings per entry, and a second shape for the same facts would drift.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ValidateFinding {
    /// The rule id, for example E002 or T005.
    #[schema(example = "T005")]
    rule: String,
    /// error, warning or info. Hard errors are what a client blocks a save on.
    #[schema(example = "warning")]
    severity: String,
    /// What is wrong, in the rule's own words.
    message: String,
    /// The one-based source line, when the finding points at one.
    line: Option<usize>,
    /// A suggested fix, when the rule has one.
    fix: Option<String>,
}

/// What `POST /validate` answers: every finding the format and temporal rule
/// families raise over the document, and how many of them are hard errors.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ValidateResponse {
    /// Every finding, format and temporal families, default severities.
    findings: Vec<ValidateFinding>,
    /// How many findings are hard errors.
    errors: usize,
}

/// `POST /validate` - the dry-run that gives an editor pre-save feedback:
/// every issue `crystalline verify`'s format (`E`) and temporal (`T`) rule
/// families would raise over the document, without writing anything or even
/// requiring the engram to exist yet.
///
/// Link, manifest, schema and quality rules need a whole domain for context
/// and are not run here; see [`crystalline_core::verify::check_document`],
/// which this handler calls unchanged. `T006` (missing write provenance) is
/// dropped by that function for the same reason it is dropped from every
/// other caller of it: a fresh, unsaved document has not been through the
/// write pipeline that stamps provenance, so flagging its absence here would
/// nag an editor about a field the save is about to add.
///
/// Refused like every other write on this surface - editor role, read-only
/// answered first - even though nothing here is ever written: a dry run that
/// bypassed those gates would let a viewer or a read-only instance run the
/// rule engine over arbitrary content, which is scope this route does not
/// mean to open. There is no engine verb to carry the read-only check, so the
/// handler makes it itself.
#[utoipa::path(
    post,
    path = "/api/v1/validate",
    tag = "engrams",
    operation_id = "validate_document",
    summary = "Pre-save validation: the findings a save would raise, without writing.",
    description = "Runs verify's format (`E`) and temporal (`T`) rule \
                   families over the document text, the same families \
                   `crystalline verify` runs for a single document. Link, \
                   manifest, schema and quality rules need a whole domain for \
                   context and are not run here.\n\n`T006` (missing write \
                   provenance) is dropped, so a fresh unsaved document is not \
                   nagged about a field the save is about to stamp. A document \
                   named into a registered domain is held to that domain's \
                   `.crystalline.yaml` rule overrides: `off` drops a rule, a \
                   severity re-ranks it.\n\nRefused \
                   like every other write on this surface - editor role, \
                   read-only answered first - even though nothing is ever \
                   written.",
    request_body = ValidateBody,
    responses(
        (
            status = 200,
            description = "Every finding, and how many are hard errors.",
            body = ValidateResponse,
            example = json!({
                "findings": [{
                    "rule": "T005",
                    "severity": "warning",
                    "message": "status is `superseded` but no `superseded_by` relation is present",
                    "line": null,
                    "fix": "add `- superseded_by [[Target]]`"
                }],
                "errors": 0
            }),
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
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 415,
            description = "The body is not `application/json`.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn validate(
    State(state): State<RestState>,
    identity: Identity,
    ApiJson(body): ApiJson<ValidateBody>,
) -> Result<Json<ValidateResponse>, ApiError> {
    let domain = body.domain.as_deref().unwrap_or("draft");
    // The dry run follows the save it checks. On a domain GitHub governs an
    // instance viewer with GitHub write saves (`require_domain_write`), so it
    // may check what it saves; everywhere else, and for every instance
    // editor, the instance role decides as before.
    // Nobody signed in keeps its 401. Any refusal on the governed path is
    // the instance role's own 403, so a governed domain the caller may not
    // see answers exactly like a name nobody registered and the dry run is
    // no oracle for which domains exist.
    match identity.require_editor() {
        Ok(_) => {}
        Err(e) if e.status == StatusCode::FORBIDDEN && state.access.governs(domain) => {
            crate::require_domain_write(&state, &identity, domain)
                .await
                .map_err(|_| e)?;
        }
        Err(e) => return Err(e),
    }
    // No engine verb runs here, so nothing else answers read-only; the
    // handler makes the check itself, ahead of running the rule engine, for
    // the same reason `save` and `remove` answer it before their own
    // preconditions: an instance that refuses writes refuses them whatever
    // the request otherwise looks like.
    crate::refuse_read_only(&state)?;
    let rel = body.path.as_deref().unwrap_or("draft.md");
    // The named domain's own overrides, the same ones `crystalline verify`
    // and `validate_engrams` apply. A domain nobody registered, or one this
    // caller may not see, has none, and the rules run at their defaults.
    let overrides = state
        .engine
        .verify_overrides(domain, &identity.scope())
        .await;
    let issues = crystalline_core::verify::apply_overrides(
        crystalline_core::verify::check_document(domain, std::path::Path::new(rel), &body.content),
        overrides.as_ref(),
    );
    let findings = findings_of(issues);
    let errors = findings.iter().filter(|f| f.severity == "error").count();
    Ok(Json(ValidateResponse { findings, errors }))
}

/// Verify issues as this surface reports them.
///
/// One mapping for two callers - this module's `/validate` and the archive
/// preview's per-entry findings - so a document checked before a save and the
/// same document checked inside an archive are described identically.
pub(super) fn findings_of(issues: Vec<crystalline_core::verify::Issue>) -> Vec<ValidateFinding> {
    issues
        .into_iter()
        .map(|i| ValidateFinding {
            rule: i.rule.to_string(),
            severity: match i.severity {
                crystalline_core::verify::Severity::Error => "error",
                crystalline_core::verify::Severity::Warning => "warning",
                crystalline_core::verify::Severity::Info => "info",
            }
            .to_string(),
            message: i.message,
            line: i.line,
            fix: i.fix,
        })
        .collect()
}

impl ValidateFinding {
    /// An error of `rule` with no line and no fix: a finding a surface adds
    /// beside the verify pass, such as an import's skill name clash (verify's
    /// K006 is an error too).
    pub(super) fn error(rule: &str, message: &str) -> ValidateFinding {
        ValidateFinding {
            rule: rule.to_string(),
            severity: "error".to_string(),
            message: message.to_string(),
            line: None,
            fix: None,
        }
    }

    /// Whether this is a hard error - the severity that withholds a document
    /// from a write. A method rather than a comparison at every call site, so
    /// nothing has to know how the severity is spelled on the wire.
    pub(super) fn is_error(&self) -> bool {
        self.severity == "error"
    }

    /// The finding as one line, for a report that has room for a reason but
    /// not for a findings list beside it.
    pub(super) fn summary(&self) -> String {
        format!("{}: {}", self.rule, self.message)
    }
}

/// `DELETE /domains/{domain}/engrams/{*permalink}` - hard delete an engram,
/// guarded by the `If-Match` token of the version being removed.
///
/// The same three answers [`save`] is held to, because the guard is the same
/// contract: 428 with no `If-Match`, 412 with a stale one (carrying the
/// version the server holds now, so a client can decide whether losing it is
/// really what it meant), 204 once it lands.
#[utoipa::path(
    delete,
    path = "/api/v1/domains/{domain}/engrams/{permalink}",
    tag = "engrams",
    operation_id = "delete_engram",
    summary = "Hard delete an engram, guarded by If-Match.",
    description = "A file domain removes the file from disk; a virtual \
                   domain drops the database rows. Guarded the same way \
                   `save` is: 428 with no `If-Match`, 412 when the token is \
                   stale (carrying the version the server holds now), 204 \
                   once it lands. A read-only instance answers 403 ahead of \
                   the precondition check, so it is never 428.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        (
            "permalink" = String,
            Path,
            description = "The engram permalink. A permalink is a path, so this \
                           segment may contain slashes: `notes/deep/gamma`.",
            example = "notes/deep/gamma",
        ),
        (
            "If-Match" = String,
            Header,
            description = "The quoted `ETag` of the version being deleted, \
                           from the detail read: the bare checksum or \
                           `\"{checksum}-{version}\"`, either way compared \
                           by checksum only.",
            example = "\"3f8a1c05e2-0.19.2\"",
        ),
    ),
    responses(
        (
            status = 204,
            description = "Deleted. No body.",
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
            description = "The caller may not write this domain (not an \
                           editor, or on a domain GitHub governs, no GitHub \
                           write), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled \
                           account. A read-only instance answers this ahead of \
                           the precondition check, so it is never 428.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain or engram.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The engram is one only the previous host of a host \
                           move has, whose row a delete here would drop; the \
                           detail names the remedy.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 412,
            description = "The `If-Match` token is stale. The body carries the \
                           version the server holds now, so a client can \
                           decide whether losing it is really what it meant.",
            body = ConflictDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 428,
            description = "No `If-Match` arrived. The token comes from the \
                           detail read.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn remove(
    State(state): State<RestState>,
    identity: Identity,
    headers: HeaderMap,
    ApiPath((domain, permalink)): ApiPath<(String, String)>,
) -> Result<Response, ApiError> {
    let target = crate::engine::ManifestTarget::Engram(&permalink);
    let (caller, admitted) = require_domain_write_at(&state, &identity, &domain, target).await?;
    // Before the If-Match parse, not after: the same reasoning as `save`'s
    // own read-only check.
    crate::refuse_read_only(&state)?;
    let token = if_match(&headers)?;
    let actor = format!("human:{}", caller.name());
    // A delete the manager fallback admitted is held to the MANIFEST the
    // engine resolves.
    match crystalline_engine::manager_write::admitted(
        admitted,
        state.engine.delete_engram_as(
            &DeleteParams {
                identifier: permalink.clone(),
                domain: domain.clone(),
                expected_checksum: Some(token),
            },
            // The same `human:` provenance the create and the retire stamp,
            // for the same reason: whose removal this is, in the spelling
            // those two write into `generated.by`.
            Some(&actor),
            &identity.scope(),
        ),
    )
    .await
    {
        Ok(_) => Ok(StatusCode::NO_CONTENT.into_response()),
        // The same stale-edit translation `save` makes, repeated rather than
        // shared for the same reason.
        Err(EngineError::Conflict(message)) if message.starts_with(STALE_EDIT) => {
            let current = state
                .engine
                .read_engram_stored(
                    &ReadParams {
                        identifier: permalink,
                        domain: Some(domain),
                        // The draft-link routes are this surface's way into a
                        // granted draft: they redeem and join through the
                        // session cookie, so a share-link never rides a REST
                        // read. The stored read for the same reason its
                        // checksum is an ETag: see
                        // `Engine::read_engram_stored`.
                        share_link: None,
                        include_images: None,
                    },
                    &identity.scope(),
                )
                .await?;
            let checksum = current["checksum"].as_str().ok_or_else(|| {
                ApiError::internal("the engram read carried no checksum to version it by")
            })?;
            let content = current["content"].as_str().unwrap_or_default().to_string();
            Ok(precondition_failed(
                message,
                &versioned_etag(checksum),
                content,
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// The prefix every refused compare-and-swap opens with, wherever the
/// comparison happened. See `engine::stale_edit_message`, which is its only
/// source; the phrase is the seam this layer classifies on, so it is spelled
/// once here rather than at each use.
pub(super) const STALE_EDIT: &str = "stale edit";

/// The detail read of an engram, answered with `status` and its `ETag`.
///
/// Both writes answer with this rather than with the engine's write receipt, so
/// there is exactly one payload shape for an engram on this surface and a
/// client that has just written one holds what the detail route would have
/// given it.
///
/// `advisory` is the write receipt the engine handed back, when the caller has
/// one: everything it carries beyond the detail read - today the neighbours
/// advisory - is copied across by [`carry_advisory`]. A plain read passes
/// `None`.
async fn detail_response(
    state: &RestState,
    domain: &str,
    permalink: &str,
    status: StatusCode,
    scope: &crate::scope::Scope,
    advisory: Option<&Value>,
) -> Result<Response, ApiError> {
    let mut value = state
        .engine
        .read_engram_stored(
            &ReadParams {
                identifier: permalink.to_string(),
                domain: Some(domain.to_string()),
                // The draft-link routes are this surface's way into a granted
                // draft: they redeem and join through the session cookie, so a
                // share-link never rides a REST read. The stored read for the
                // same reason its checksum is an ETag: see
                // `Engine::read_engram_stored`.
                share_link: None,
                include_images: None,
            },
            scope,
        )
        .await?;
    if let Some(receipt) = advisory {
        carry_advisory(&mut value, receipt);
    }
    let etag = etag(&value)?;
    let mut resp = (status, Json(value)).into_response();
    resp.headers_mut().insert(ETAG, etag);
    Ok(resp)
}

/// Copy what a write receipt carries beyond the detail read onto the detail the
/// route answers with. The detail is what the editor renders; these ride beside
/// it under the same keys the MCP receipt uses, so one reader learns one shape.
///
/// Three independent things travel here. The neighbours advisory is a pair -
/// `similar` and `guidance` - and travels as a pair or not at all. The title
/// notices are their own: a write can produce a surprising permalink with no
/// neighbour in sight. The close-folder hint is a pair too, `close_folders`
/// and `folder_guidance`.
///
/// Safe to do before [`etag`] runs: the tag is taken from the payload's own
/// `checksum`, which is the version of the engram on disk, rather than hashed
/// over the body being served, so extra keys cannot move it.
fn carry_advisory(detail: &mut Value, receipt: &Value) {
    let Value::Object(detail) = detail else {
        return;
    };
    if let (Some(similar), Some(guidance)) = (receipt.get("similar"), receipt.get("guidance")) {
        detail.insert("similar".to_string(), similar.clone());
        detail.insert("guidance".to_string(), guidance.clone());
    }
    if let Some(notices) = receipt.get("notices") {
        detail.insert("notices".to_string(), notices.clone());
    }
    if let (Some(folders), Some(guidance)) =
        (receipt.get("close_folders"), receipt.get("folder_guidance"))
    {
        detail.insert("close_folders".to_string(), folders.clone());
        detail.insert("folder_guidance".to_string(), guidance.clone());
    }
}

/// The strong validator for the engram this read returned: the engine's
/// checksum, versioned (see [`super::versioned_etag`]) and quoted the way RFC
/// 9110 requires of a strong one.
///
/// The engine's `checksum` is reused rather than the content hashed a second
/// time here, and not to save the hash: it is the same value `edit_engram`
/// compares an `expected_checksum` against, so the tag a client reads out of a
/// response is exactly the token a later `If-Match` can be turned into (which
/// accepts the bare checksum too), with one definition of what version an
/// engram is at rather than two that agree until one of them moves. The
/// version half exists because this JSON's own shape can change between
/// releases, so a browser holding a 304 from an older daemon is answered
/// fresh instead of kept on a shape the client has never seen.
///
/// The error branch is unreachable under the current engine, which always emits
/// `checksum` from a read; it guards against a future contract break, loudly,
/// rather than letting an engram be served without a version.
fn etag(value: &Value) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(&format!("\"{}\"", engram_tag(value)?))
        .map_err(|_| ApiError::internal("the engram's checksum is not a usable ETag"))
}

/// The unquoted tag [`etag`] sends: the [`versioned_etag`] of the checksum,
/// plus [`READ_ONLY_TAG_SUFFIX`] when this answer says `read_only: true`. A
/// caller who may write keeps the plain versioned tag.
fn engram_tag(value: &Value) -> Result<String, ApiError> {
    let tag = versioned_etag(checksum_of(value)?);
    Ok(if value["read_only"] == Value::Bool(true) {
        format!("{tag}{READ_ONLY_TAG_SUFFIX}")
    } else {
        tag
    })
}

/// The raw checksum an engram read carries, unquoted: what [`etag`] wraps into
/// a header, and what a conditional read's `If-None-Match` compares against.
/// Split out from `etag` because the detail route needs the bare token for the
/// comparison as well as the quoted header.
fn checksum_of(value: &Value) -> Result<&str, ApiError> {
    value["checksum"]
        .as_str()
        .ok_or_else(|| ApiError::internal("the engram read carried no checksum to version it by"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tag is a quoted strong validator, which is what an `If-Match`
    /// comparison later depends on: unquoted or `W/`-prefixed would not
    /// match. It carries this binary's own version beside the checksum, so a
    /// shape change between releases is never masked by a stale 304.
    #[test]
    fn the_etag_is_the_quoted_versioned_checksum() {
        let value = serde_json::json!({ "checksum": "abc123", "content": "hi" });
        assert_eq!(
            etag(&value).unwrap(),
            format!("\"abc123-{}\"", crystalline_core::VERSION)
        );
    }

    /// A read-only answer's tag carries the suffix, so it never matches the
    /// tag of an answer for a caller who may write.
    #[test]
    fn a_read_only_answer_tags_itself_apart() {
        let value = serde_json::json!({ "checksum": "abc123", "read_only": true });
        assert_eq!(
            etag(&value).unwrap(),
            format!("\"abc123-{}-ro\"", crystalline_core::VERSION)
        );
    }

    /// A response with no checksum is an engine contract this layer cannot
    /// paper over, so it says so loudly instead of dropping the header and
    /// leaving a client to think the engram has no version.
    #[test]
    fn a_read_without_a_checksum_is_an_internal_error() {
        let err = etag(&serde_json::json!({ "content": "hi" })).unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }
}
