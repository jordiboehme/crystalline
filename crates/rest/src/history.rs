//! The history of a page: its versions on GitHub, one of them beside the one
//! before it, and bringing one back. Who may read or restore what is the
//! engine's decision (`crystalline_engine`'s `history`); this module checks
//! the shape of a request and maps the answers.
//!
//! One set of routes for both kinds of page: `engram` or `reflection` names
//! it. A stale restore answers as the save of that kind does, 412 for an
//! engram and 409 for a Reflection page.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use crystalline_remote::backup_message::{SOMEONE, clean_name};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};

use super::auth::Identity;
use super::engrams::STALE_EDIT;
use super::reflection_pages::typed_value;
use super::reflections::{caller, reflection_error, refuse_anonymous};
use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, ConflictDetail, ProblemDetail, RestState, display_names,
    precondition_failed, refuse_read_only, versioned_etag,
};
use crate::auth_store::AuthStore;
use crate::engine::{ACTOR_MAX_CHARS, EngineError, HistoryPage};
use crate::params::ReadParams;
use crate::scope::Scope;

/// The last page of the list that is served. Each one costs a call to GitHub
/// the first time.
const LAST_PAGE: i64 = 100;

const ONE_ADDRESS: &str =
    "name one page: `engram` with its permalink or `reflection` with its path, not both";

const ANONYMOUS_RESTORE: &str =
    "anonymous visitors cannot restore a version of a page; sign in to restore it";

/// The page a request names.
fn address<'a>(
    engram: Option<&'a str>,
    reflection: Option<&'a str>,
) -> Result<HistoryPage<'a>, ApiError> {
    let named = |name: Option<&'a str>| name.filter(|name| !name.is_empty());
    match (named(engram), named(reflection)) {
        (Some(permalink), None) => Ok(HistoryPage::Engram(permalink)),
        (None, Some(path)) => Ok(HistoryPage::Reflection(path)),
        _ => Err(ApiError::unprocessable(ONE_ADDRESS)),
    }
}

/// The page of the list, the first one when none is named.
fn list_page(page: Option<i64>) -> Result<u32, ApiError> {
    page.map_or(Some(1), |page| {
        u32::try_from(page)
            .ok()
            .filter(|_| (1..=LAST_PAGE).contains(&page))
    })
    .ok_or_else(|| ApiError::unprocessable(format!("page must be between 1 and {LAST_PAGE}")))
}

/// An engine error, as the routes of this kind of page answer it.
fn history_error(page: HistoryPage<'_>, e: EngineError) -> ApiError {
    match page {
        HistoryPage::Engram(_) => e.into(),
        HistoryPage::Reflection(_) => reflection_error(e),
    }
}

/// Who wrote a version, from the `generated.by` of its text, without a login.
///
/// A person is the display name of the account. An agent keeps its own name
/// and loses the person it worked for, `client for login`, which is
/// `client-for-login` in a file. What can be a login after that is
/// [`SOMEONE`], and so is every name while the accounts cannot be read.
async fn writer_name(auth: &AuthStore, by: &str) -> String {
    let is_address = |name: &str| {
        name.split_whitespace()
            .any(|word| word.trim_matches('@').contains('@'))
    };
    if let Some((_, login)) = by
        .split_once(':')
        .filter(|(kind, _)| kind.trim().eq_ignore_ascii_case("human"))
    {
        let plain = |name: &str| name.trim_start_matches('@').to_lowercase();
        return display_names::one(auth, login.trim())
            .await
            .map(|name| clean_name(&name))
            .filter(|name| plain(name) != plain(login.trim()) && !is_address(name))
            .unwrap_or_else(|| SOMEONE.to_string());
    }
    let by = clean_name(by);
    // The first one: the server lets no agent have the word in its name, and
    // a login may hold it.
    let folded = by.to_ascii_lowercase().replace(' ', "-");
    let agent = if folded.starts_with("for-") {
        ""
    } else {
        &by[..folded.find("-for-").unwrap_or(by.len())]
    };
    // A login that leaves no room for the agent's name stands alone.
    let cut = by.chars().count() + "-for-".len() >= ACTOR_MAX_CHARS;
    if agent.is_empty() || cut || is_address(agent) || names_a_login(auth, agent).await {
        return SOMEONE.to_string();
    }
    agent.to_string()
}

/// Whether a word of `name` is the login of an account here, or might be one.
async fn names_a_login(auth: &AuthStore, name: &str) -> bool {
    // A login may hold any sign but a space, so a word counts whole and in
    // its parts.
    let parts = name.split(|c: char| !(c.is_alphanumeric() || "-_.".contains(c)));
    let words: BTreeSet<&str> = name
        .split_whitespace()
        .chain(parts)
        .filter(|word| !word.is_empty())
        .collect();
    for word in words {
        match auth.user(word).await {
            Ok(None) => {}
            Ok(Some(_)) => return true,
            Err(e) => {
                tracing::warn!(error = %e, "a writer's name could not be checked; showing nobody");
                return true;
            }
        }
    }
    false
}

/// The 412 of an engram that changed since, with the text and the ETag it has
/// now: what `engrams::save` answers for the same refusal.
async fn stale_engram(
    state: &RestState,
    domain: String,
    permalink: String,
    scope: &Scope,
    message: String,
) -> Result<Response, ApiError> {
    let current = state
        .engine
        .read_engram_stored(
            &ReadParams {
                identifier: permalink,
                domain: Some(domain),
                share_link: None,
                include_images: None,
            },
            scope,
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

/// The query of `GET /domains/{domain}/history`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    /// An engram, by its permalink. Exactly one of `engram` and `reflection`.
    #[param(example = "runbooks/deploy")]
    engram: Option<String>,
    /// A Reflection page, by its path inside reflections/.
    #[param(example = "guides/deploying.md")]
    reflection: Option<String>,
    /// The page of the list, 1 to 100. Default 1.
    #[param(minimum = 1, maximum = 100)]
    page: Option<i64>,
}

/// The query of `GET /domains/{domain}/history/version`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct VersionQuery {
    /// An engram, by its permalink. Exactly one of `engram` and `reflection`.
    #[param(example = "runbooks/deploy")]
    engram: Option<String>,
    /// A Reflection page, by its path inside reflections/.
    #[param(example = "guides/deploying.md")]
    reflection: Option<String>,
    /// The page of the list that showed the version, 1 to 100. Default 1.
    #[param(minimum = 1, maximum = 100)]
    page: Option<i64>,
    /// The version, by the `commit` the list gave.
    commit: String,
}

/// What `POST /domains/{domain}/history/restore` takes.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RestoreVersionBody {
    /// An engram, by its permalink. Exactly one of `engram` and `reflection`.
    #[schema(example = "runbooks/deploy")]
    pub engram: Option<String>,
    /// A Reflection page, by its path inside reflections/.
    pub reflection: Option<String>,
    /// The page of the list that showed the version, 1 to 100. Default 1.
    #[schema(minimum = 1, maximum = 100)]
    pub page: Option<i64>,
    /// The version, by the `commit` the list gave.
    pub commit: String,
    /// The `checksum` the page's own read answered. A page that changed since
    /// is not written.
    pub expected_checksum: String,
}

/// One version in the list.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PageVersionEntry {
    /// The commit, which names the version on the other two routes.
    pub commit: String,
    /// When it was made; null when GitHub names no time.
    #[schema(required = true, format = DateTime, example = "2026-12-01T10:00:00Z")]
    pub at: Option<String>,
    /// Who changed the page. For an engram the author name git has, for a
    /// Reflection page the names its backup gives. `Someone` stands for a
    /// person with no name to show.
    #[schema(example = json!(["Anna A", "Someone"]))]
    pub authors: Vec<String>,
    /// A backup by this server that names nobody. Only for a Reflection page.
    pub server_backup: bool,
    /// The first line of the commit message. Null for a Reflection page and
    /// for a domain that is a folder of its repository.
    #[schema(required = true)]
    pub message: Option<String>,
    /// The commit on GitHub; null for somebody who reads the Reflection and
    /// not the engrams.
    #[schema(required = true)]
    pub url: Option<String>,
}

/// What `GET /domains/{domain}/history` answers.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PageHistoryResponse {
    /// False when the page has no history here: its domain is not connected
    /// to GitHub. The list is empty then.
    pub connected: bool,
    /// Newest first, at most 20.
    pub versions: Vec<PageVersionEntry>,
    /// Whether the next page of the list may hold older ones.
    pub more: bool,
    /// Whether the page differs from its newest version on GitHub. Absent
    /// when `connected` is false and for a reader of a Reflection page who
    /// does not curate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_here: Option<bool>,
    /// Why this Reflection page is not in the backup, in a sentence, for a
    /// curator. Absent when nothing holds it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
}

/// What `GET /domains/{domain}/history/version` answers.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PageVersionResponse {
    /// The version.
    pub commit: String,
    /// The page's text in this version, null when it cannot be shown. A
    /// Reflection page comes without its `reflection:` record.
    #[schema(required = true)]
    pub text: Option<String>,
    /// The text of the version before. Null for the first version and when
    /// that text cannot be shown; `note` says so then.
    #[schema(required = true)]
    pub before: Option<String>,
    /// Lines added since the version before; null when there is nothing to
    /// compare.
    #[schema(required = true)]
    pub added: Option<u64>,
    /// Lines removed since the version before; null like `added`.
    #[schema(required = true)]
    pub removed: Option<u64>,
    /// Who the engram's own text names as its writer: a display name, an
    /// agent's name or `Someone`, never a login. Null when it names nobody
    /// and for a Reflection page.
    #[schema(required = true, example = "Anna A")]
    pub writer: Option<String>,
    /// Whether this caller may restore this version now.
    pub restorable: bool,
    /// Why a text is missing, in a sentence to show. Absent when nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `GET /domains/{domain}/history` - the versions of one page.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/history",
    tag = "history",
    operation_id = "get_page_history",
    summary = "The versions of an engram or a Reflection page on GitHub.",
    description = "For signed-in accounts that may read the page. Newest \
                   first, 20 on a page of the list. An engram's versions are \
                   its commits on the tracked branch, a Reflection page's the \
                   backups of its Reflection. The first reader of a page of \
                   the list costs one call to GitHub, the next ones none.",
    params(("domain" = String, Path, description = "The domain."), HistoryQuery),
    responses(
        (status = 200, description = "The versions.", body = PageHistoryResponse),
        (
            status = 400,
            description = "A query that does not read.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity, on an instance without an anonymous \
                           viewer.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The anonymous viewer: the history is for people \
                           who are signed in.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain or page, or none this caller may see.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The Reflection is not here, as its page's own read \
                           says.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "Not exactly one of `engram` and `reflection`, a \
                           `page` outside 1 to 100, or GitHub does not show \
                           the repository (the reason is in the server's log).",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub does not answer, or limits this server; then \
                           `Retry-After` says how long.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn list(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiQuery(q): ApiQuery<HistoryQuery>,
) -> Result<Json<PageHistoryResponse>, ApiError> {
    let page = address(q.engram.as_deref(), q.reflection.as_deref())?;
    let n = list_page(q.page)?;
    let answer = state
        .engine
        .page_history(&domain, page, n, &caller(&identity))
        .await
        .map_err(|e| history_error(page, e))?;
    typed_value(answer, "history").map(Json)
}

/// `GET /domains/{domain}/history/version` - one version and the one before.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/history/version",
    tag = "history",
    operation_id = "get_page_version",
    summary = "One version of a page beside the version before it.",
    description = "For signed-in accounts that may read the page. `commit` \
                   and `page` are the ones the list gave; a commit that is \
                   not in this page's list is not read. Costs at most two \
                   reads on GitHub the first time.",
    params(("domain" = String, Path, description = "The domain."), VersionQuery),
    responses(
        (status = 200, description = "The version.", body = PageVersionResponse),
        (
            status = 400,
            description = "A query that does not read, or no `commit`.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity, on an instance without an anonymous \
                           viewer.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The anonymous viewer: the history is for people \
                           who are signed in.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain or page, none this caller may see, \
                           or no such version of the page.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The Reflection is not here, as its page's own read \
                           says.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "Not exactly one of `engram` and `reflection`, a \
                           `page` outside 1 to 100, or GitHub does not show \
                           the repository (the reason is in the server's log).",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub does not answer, or limits this server; then \
                           `Retry-After` says how long.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn version(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiQuery(q): ApiQuery<VersionQuery>,
) -> Result<Json<PageVersionResponse>, ApiError> {
    let page = address(q.engram.as_deref(), q.reflection.as_deref())?;
    let n = list_page(q.page)?;
    let answer = state
        .engine
        .page_version(&domain, page, n, &q.commit, &caller(&identity))
        .await
        .map_err(|e| history_error(page, e))?;
    let mut answer: PageVersionResponse = typed_value(answer, "version")?;
    if let Some(by) = &answer.writer {
        answer.writer = Some(writer_name(&state.auth, by).await);
    }
    Ok(Json(answer))
}

/// `POST /domains/{domain}/history/restore` - an old version as a new edit.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/history/restore",
    tag = "history",
    operation_id = "restore_page_version",
    summary = "Save an old version of a page as its text now.",
    description = "An ordinary save of the old text by the caller, with the \
                   rights and rules of a save: in a domain that reviews \
                   changes an engram becomes the caller's draft. An engram \
                   keeps its address; a Reflection page keeps its settings \
                   and the sources of its sections. A MANIFEST and a retired \
                   page are not restored.",
    params(("domain" = String, Path, description = "The domain.")),
    request_body = RestoreVersionBody,
    responses(
        (
            status = 200,
            description = "Saved. The receipt of the save: for an engram with \
                           `domain`, `permalink` and `checksum`, for a \
                           Reflection page as `PUT \
                           /domains/{domain}/reflections/{path}` answers.",
            body = Object,
        ),
        (
            status = 400,
            description = "The body is not JSON.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "The anonymous viewer, or no identity: sign in to \
                           restore a version.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "A caller who may read the page and not change it, \
                           a request without its CSRF token, or a read-only \
                           instance or domain.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain or page, none this caller may see, \
                           or no such version of the page.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "Nothing is written. A Reflection page that changed \
                           since `expected_checksum` (detail starting \"stale \
                           edit\"), or a Reflection that is not here. For an \
                           engram and a page: only the previous host of a \
                           host move has the file, or another instance hosts \
                           the domain; the detail names the remedy.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 412,
            description = "An engram that changed since `expected_checksum`. \
                           Nothing is written, and the body carries the text \
                           the server holds now.",
            body = ConflictDetail,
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
            description = "A field that is missing, not exactly one of \
                           `engram` and `reflection`, a `page` outside 1 to \
                           100, a version that cannot be \
                           restored (the detail says why), or GitHub does not \
                           show the repository.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub does not answer, or limits this server; then \
                           `Retry-After` says how long.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn restore(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<RestoreVersionBody>,
) -> Result<Response, ApiError> {
    let page = address(body.engram.as_deref(), body.reflection.as_deref());
    // Before all else, as every write does it: a domain the visitor does not
    // see is unknown, and any other answer is to sign in.
    if matches!(page, Ok(HistoryPage::Reflection(_))) {
        refuse_anonymous(&state, &identity, &domain, ANONYMOUS_RESTORE).await?;
    } else if identity.user.is_none() {
        let scope = identity.scope();
        state.engine.require_domain(&domain, &scope).await?;
        return Err(ApiError::unauthorized(ANONYMOUS_RESTORE));
    }
    refuse_read_only(&state)?;
    let page = page?;
    let n = list_page(body.page)?;
    let restored: Result<Value, EngineError> = state
        .engine
        .restore_page_version(
            &domain,
            page,
            n,
            &body.commit,
            &body.expected_checksum,
            &caller(&identity),
        )
        .await;
    match (page, restored) {
        (HistoryPage::Engram(_), Ok(receipt)) => {
            // A full address saves in the domain it names, not in the path's.
            match receipt["domain"].as_str() {
                Some(saved_in) => crate::maintenance::record_pending(saved_in),
                None => tracing::warn!("a restore named no domain; no sweep is noted for it"),
            }
            Ok(Json(receipt).into_response())
        }
        (HistoryPage::Reflection(_), Ok(receipt)) => Ok(Json(receipt).into_response()),
        (HistoryPage::Engram(permalink), Err(EngineError::Conflict(message)))
            if message.starts_with(STALE_EDIT) =>
        {
            let permalink = permalink.to_string();
            stale_engram(&state, domain, permalink, &identity.scope(), message).await
        }
        (page, Err(e)) => Err(history_error(page, e)),
    }
}
