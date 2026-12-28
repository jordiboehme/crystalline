//! Making this server the Reflection home of a GitHub-connected domain, for
//! an instance admin: the routes on [`Engine`]'s takeover. The engine holds
//! every rule and words every refusal.
//!
//! A start answers once its first step is saved and does not wait for the
//! restore, which can download for minutes. The client follows the step with
//! the status route.
//!
//! [`Engine`]: crate::engine::Engine

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};

use super::auth::Identity;
use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, Caller, ProblemDetail, RestState, refuse_read_only,
};
use crate::engine::{self, BackupChoice, ConfirmedTakeover, EngineError, ShareActor};

/// Where a takeover stands.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[expect(dead_code, reason = "a schema type only")]
pub enum TakeoverStep {
    /// No takeover ran here.
    None,
    /// The new home goes to GitHub, or is there and not pulled yet.
    ChangingHome,
    /// The new home waits in the pull request `number`.
    WaitingMerge,
    /// This server is the home, and its Reflection folder is being replaced.
    Restoring,
    /// The Reflection is here.
    Done,
    /// It ended with nothing replaced: cancelled, the pull request closed, or
    /// another server became the home (then `last_error` says so).
    Declined,
    /// This server's backup waits for a choice.
    BackupHeld,
}

/// What the button does.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverMode {
    /// Another server is the home, or none is.
    TakeOver,
    /// This server is the home, so only the restore runs.
    Restore,
}

/// A file of the backup that is too large to restore.
#[derive(Debug, Serialize, ToSchema)]
pub struct TooLargeFile {
    /// Its path below the Reflection folder.
    path: String,
    /// Its size in bytes.
    bytes: u64,
}

/// Where the takeover of a domain's Reflection stands. The fields from
/// `home` on are the preview's, and are absent without it. The route passes
/// the engine's answer through unchanged; this names its shape for the
/// generated client.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReflectionTakeover {
    /// `null` when the record of the last takeover cannot be read;
    /// `last_error` says why, and a new start writes a new one.
    #[schema(required)]
    step: Option<TakeoverStep>,
    /// `null` when neither is offered: the domain has no GitHub repository or
    /// no Reflection.
    #[schema(required)]
    mode: Option<TakeoverMode>,
    /// Why none can start right now, in one sentence.
    #[schema(required)]
    refusal: Option<String>,
    /// The pull request that waits for its merge.
    #[schema(required)]
    number: Option<u64>,
    /// Where a person opens it.
    #[schema(required)]
    url: Option<String>,
    /// The home before the last takeover.
    #[schema(required)]
    old_home: Option<String>,
    /// How many files were restored; in a preview, how many would be.
    files: u64,
    /// The folder on the server that keeps the old Reflection.
    #[schema(required)]
    set_aside: Option<String>,
    /// When the restore finished, RFC 3339.
    #[schema(required)]
    finished_at: Option<String>,
    /// Why the last try failed, or what the takeover waits for.
    #[schema(required)]
    last_error: Option<String>,
    /// When the server tries again, RFC 3339; `null` when that is now, or
    /// when it waits for something else.
    #[schema(required)]
    next_try: Option<String>,
    /// Whether the cancel route has something to cancel: true while the change
    /// is not on the connected branch, as far as this server knows.
    can_cancel: bool,
    /// Preview: the home the MANIFEST on GitHub names now.
    home: Option<String>,
    /// Preview: this server's address.
    #[schema(nullable = false)]
    new_home: Option<String>,
    /// Preview: whether the evolve loop moves here too.
    #[schema(nullable = false)]
    evolve_moves: Option<bool>,
    /// Preview: the server the evolve loop runs on now.
    evolve_home: Option<String>,
    /// Preview: when the backup was made, RFC 3339; `null` when the backup
    /// branch does not tell.
    backup_at: Option<String>,
    /// Preview: files only this server has. They are set aside.
    #[schema(nullable = false)]
    only_here: Option<Vec<String>>,
    /// Preview: files that differ from the backup. They are set aside.
    #[schema(nullable = false)]
    differs: Option<Vec<String>>,
    /// Preview: files that stay on GitHub only.
    #[schema(nullable = false)]
    too_large: Option<Vec<TooLargeFile>>,
    /// Preview: `true` for a commit onto the connected branch, `false` for a
    /// pull request.
    #[schema(nullable = false)]
    direct: Option<bool>,
}

/// One domain whose Reflection this server could take over, or takes over.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReflectionTakeoverRow {
    /// The domain.
    domain: String,
    /// The other server, also while the takeover from it runs.
    home: String,
    /// As in `ReflectionTakeover`.
    #[schema(required)]
    step: Option<TakeoverStep>,
    /// Why this domain cannot be taken over right now.
    #[schema(required)]
    refusal: Option<String>,
    /// The pull request that waits for its merge.
    #[schema(required)]
    number: Option<u64>,
    /// Where a person opens it.
    #[schema(required)]
    url: Option<String>,
    /// Why the last try failed, or what the takeover waits for.
    #[schema(required)]
    last_error: Option<String>,
    /// When the server tries again, RFC 3339.
    #[schema(required)]
    next_try: Option<String>,
    /// Whether the cancel route has something to cancel: true while the change
    /// is not on the connected branch, as far as this server knows.
    can_cancel: bool,
}

/// The answer of `GET /reflection/takeovers`.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReflectionTakeovers {
    /// Sorted by name.
    domains: Vec<ReflectionTakeoverRow>,
}

/// The query of the status route.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TakeoverQuery {
    /// Also say what a start would do. This asks GitHub and downloads the
    /// backup, so it can take a while; nothing is written.
    #[serde(default)]
    #[param(required = false)]
    preview: bool,
}

/// What the admin read in the preview and confirmed. The start is refused
/// when it would do something else by now.
#[derive(Debug, Deserialize, ToSchema)]
pub struct TakeoverStartBody {
    /// The preview's `mode`.
    mode: TakeoverMode,
    /// The preview's `home`: `null` when the MANIFEST on GitHub names none.
    #[serde(deserialize_with = "named")]
    #[schema(required)]
    home: Option<String>,
}

/// A field that may be `null` but not absent.
fn named<'de, D: Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(value)
}

/// What an admin does with a backup that is held.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverChoice {
    /// Restore the Reflection from the backup branch again.
    RestoreAgain,
    /// Keep this server's files and back them up over the branch.
    KeepHere,
}

/// The body of the resolve route.
#[derive(Debug, Deserialize, ToSchema)]
pub struct TakeoverChoiceBody {
    /// What to do.
    choice: TakeoverChoice,
}

/// An engine error for an instance admin, who reads the engine's own
/// sentence: the shared mapping words some of them anew, because it does not
/// know who asks. A refusal is a 409, since the request is fine and the
/// domain or the server is not ready for it.
pub(super) fn takeover_error(e: EngineError) -> ApiError {
    let sentence = match &e {
        // The first is the same sentence on every route, and the others hold
        // a path or a cause that belongs in the log.
        EngineError::ReadOnly | EngineError::Io { .. } | EngineError::Internal(_) => None,
        e => Some(e.to_string()),
    };
    let error = ApiError::from(e);
    match sentence {
        Some(sentence) if error.status == http::StatusCode::UNPROCESSABLE_ENTITY => {
            ApiError::conflict(sentence)
        }
        Some(sentence) if error.cause.is_none() => ApiError {
            detail: sentence,
            ..error
        },
        _ => error,
    }
}

/// The admin as a share sees them.
pub(super) fn actor(caller: &Caller) -> ShareActor {
    ShareActor::Account(caller.name().to_string())
}

#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/reflection/takeover",
    tag = "reflection",
    operation_id = "get_reflection_takeover",
    summary = "Where the takeover of a domain's Reflection stands.",
    description = "Instance admins only. Without `preview` this asks GitHub \
                   nothing, so a client may poll it while `step` is \
                   `changing_home` or `restoring`. Served on a read-only \
                   instance, the preview is not.",
    params(("domain" = String, Path, description = "The domain."), TakeoverQuery),
    responses(
        (
            status = 200,
            description = "The step, and with `preview` what a start would do. \
                           `mode` is `null` for a domain without a GitHub \
                           repository or a Reflection. `step` is `null` when \
                           the record of the last takeover cannot be read; \
                           `last_error` says why, and a new start writes a \
                           new one.",
            body = ReflectionTakeover,
            example = json!({
                "step": "waiting_merge", "mode": "take_over", "refusal": null,
                "number": 7, "url": "https://github.com/acme/kb/pull/7",
                "old_home": "https://old.example.com", "files": 0,
                "set_aside": null, "finished_at": null, "last_error": null,
                "next_try": "2026-12-21T12:05:00Z", "can_cancel": true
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
            description = "The caller is no instance admin, or a preview was \
                           asked of a read-only instance or domain.",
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
            description = "Preview only: a start would be refused, and the \
                           detail says why.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "Preview only: GitHub did not answer as it should, \
                           and the detail says how.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub limits this server; `Retry-After` says how \
                           long when GitHub names a time.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn status(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiQuery(query): ApiQuery<TakeoverQuery>,
) -> Result<Json<Value>, ApiError> {
    identity.require_admin()?;
    let answer = if query.preview {
        refuse_read_only(&state)?;
        state.engine.reflection_takeover_preview(&domain).await
    } else {
        state.engine.reflection_takeover_status(&domain).await
    };
    answer.map(Json).map_err(takeover_error)
}

#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/reflection/takeover",
    tag = "reflection",
    operation_id = "start_reflection_takeover",
    summary = "Make this server the home of a domain's Reflection.",
    description = "Instance admins only. Writes this server into the MANIFEST \
                   on GitHub (a commit, or a pull request that must be merged) \
                   and then replaces the Reflection folder with the backup; \
                   the old folder is kept. When this server is the home \
                   already, only the restore runs.\n\nThe body repeats \
                   what the preview said and the admin confirmed. When the \
                   MANIFEST on GitHub names another home by now, or the start \
                   would do the other thing, nothing is started and the \
                   answer is a 409; ask for a new preview then.\n\nThe \
                   answer comes as \
                   soon as the first step is saved and does not wait for \
                   GitHub's side or for the restore: `step` is \
                   `changing_home`, or `restoring` when the home is here \
                   already. Before that the server checks everything that \
                   refuses a start, which includes one download of the \
                   backup. The rest goes on in the server, also when the \
                   client goes away. Poll the status route while `step` is \
                   `changing_home` or `restoring`; what fails from here on is \
                   in its `last_error`, and the server tries again by itself. \
                   While a takeover of this domain runs, a second start \
                   changes nothing and answers the step it is at, except for \
                   one whose change did not reach GitHub: that is sent again \
                   as this admin.",
    params(("domain" = String, Path, description = "The domain.")),
    request_body = TakeoverStartBody,
    responses(
        (
            status = 200,
            description = "It started, or one runs already. The step it is at \
                           now.",
            body = ReflectionTakeover,
            example = json!({
                "step": "changing_home", "mode": "take_over", "refusal": null,
                "number": null, "url": null,
                "old_home": "https://old.example.com", "files": 0,
                "set_aside": null, "finished_at": null, "last_error": null,
                "next_try": null, "can_cancel": true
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
            description = "The caller is no instance admin, the request did \
                           not echo its CSRF token, or this instance or the \
                           domain is read-only.",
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
            description = "Nothing was started, and the detail says why.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "`mode` is neither `take_over` nor `restore`, or \
                           a field is missing.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "Nothing was started, because GitHub did not answer \
                           as it should; the detail says how.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub limits this server; `Retry-After` says how \
                           long when GitHub names a time.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn start(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<TakeoverStartBody>,
) -> Result<Json<Value>, ApiError> {
    let caller = identity.require_admin()?;
    refuse_read_only(&state)?;
    let confirmed = ConfirmedTakeover {
        mode: match body.mode {
            TakeoverMode::TakeOver => engine::TakeoverMode::TakeOver,
            TakeoverMode::Restore => engine::TakeoverMode::Restore,
        },
        home: body.home,
    };
    state
        .engine
        .begin_reflection_takeover(&domain, &confirmed, actor(&caller), caller.name())
        .await
        .map(Json)
        .map_err(takeover_error)
}

#[utoipa::path(
    delete,
    path = "/api/v1/domains/{domain}/reflection/takeover",
    tag = "reflection",
    operation_id = "cancel_reflection_takeover",
    summary = "Cancel a takeover that waits for its change on GitHub.",
    description = "Instance admins only. Closes the pull request; nothing on \
                   this server has changed by then. Once the change is on the \
                   connected branch it cannot be cancelled: the restore runs, \
                   and `POST /domains/{domain}/reflection/restore/skip` stops \
                   that.",
    params(("domain" = String, Path, description = "The domain.")),
    responses(
        (
            status = 200,
            description = "Cancelled; `step` is `declined`.",
            body = ReflectionTakeover,
            example = json!({
                "step": "declined", "mode": "take_over", "refusal": null,
                "number": null, "url": null,
                "old_home": "https://old.example.com", "files": 0,
                "set_aside": null, "finished_at": null, "last_error": null,
                "next_try": null, "can_cancel": false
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
            description = "The caller is no instance admin, the request did \
                           not echo its CSRF token, or this instance or the \
                           domain is read-only.",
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
            description = "Nothing waits, or the change is on GitHub already \
                           or may be; the detail says which.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "Not cancelled, because GitHub did not answer as it \
                           should; the detail says how.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub limits this server; `Retry-After` says how \
                           long when GitHub names a time.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn cancel(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    let caller = identity.require_admin()?;
    refuse_read_only(&state)?;
    state
        .engine
        .cancel_reflection_takeover(&domain, actor(&caller), caller.name())
        .await
        .map(Json)
        .map_err(takeover_error)
}

#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/reflection/takeover/resolve",
    tag = "reflection",
    operation_id = "resolve_reflection_takeover",
    summary = "Decide what happens to a held Reflection backup.",
    description = "Instance admins only, while `step` is `backup_held`: a \
                   restore was stopped, or another server wrote to the backup \
                   branch. `restore_again` replaces the Reflection folder \
                   with the backup once more; the answer comes when the step \
                   `restoring` is saved, as for a start. `keep_here` keeps \
                   this server's files, and the next backup writes them over \
                   the branch, whose history keeps the others; `step` is \
                   `done` then.",
    params(("domain" = String, Path, description = "The domain.")),
    request_body = TakeoverChoiceBody,
    responses(
        (
            status = 200,
            description = "The choice is saved. The step it led to.",
            body = ReflectionTakeover,
            example = json!({
                "step": "restoring", "mode": "restore", "refusal": null,
                "number": null, "url": null,
                "old_home": "https://new.example.com", "files": 0,
                "set_aside": null, "finished_at": null, "last_error": null,
                "next_try": null, "can_cancel": false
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
            description = "The caller is no instance admin, the request did \
                           not echo its CSRF token, or this instance or the \
                           domain is read-only.",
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
            description = "No backup is held, or it cannot be settled now; \
                           the detail says why.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "`choice` is neither `restore_again` nor \
                           `keep_here`.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "Nothing was decided, because GitHub did not answer \
                           as it should; the detail says how.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub limits this server; `Retry-After` says how \
                           long when GitHub names a time.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn resolve(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<TakeoverChoiceBody>,
) -> Result<Json<Value>, ApiError> {
    identity.require_admin()?;
    refuse_read_only(&state)?;
    let choice = match body.choice {
        TakeoverChoice::RestoreAgain => BackupChoice::RestoreAgain,
        TakeoverChoice::KeepHere => BackupChoice::KeepHere,
    };
    state
        .engine
        .begin_reflection_backup_choice(&domain, choice)
        .await
        .map(Json)
        .map_err(takeover_error)
}

#[utoipa::path(
    get,
    path = "/api/v1/reflection/takeovers",
    tag = "reflection",
    operation_id = "list_reflection_takeovers",
    summary = "The Reflections this server could take over from another one.",
    description = "Instance admins only. The domains connected to GitHub \
                   whose Reflection has its home on another server, and those \
                   whose takeover from another server runs. A domain without \
                   a Reflection, without a home or with its home here is not \
                   listed. Asks GitHub nothing; preview, start and cancel \
                   are the routes of each domain.",
    responses(
        (
            status = 200,
            description = "One row per domain, sorted by name. A domain that \
                           cannot be taken over right now says why in \
                           `refusal`.",
            body = ReflectionTakeovers,
            example = json!({ "domains": [
                {
                    "domain": "eng", "home": "https://old.example.com",
                    "step": "none", "refusal": null, "number": null,
                    "url": null, "last_error": null, "next_try": null, "can_cancel": false
                },
                {
                    "domain": "ops", "home": "https://old.example.com",
                    "step": "none",
                    "refusal": "'ops' has open sync conflicts; resolve them first: MANIFEST.md",
                    "number": null, "url": null, "last_error": null,
                    "next_try": null, "can_cancel": false
                }
            ] }),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller is no instance admin.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn list(
    State(state): State<RestState>,
    identity: Identity,
) -> Result<Json<Value>, ApiError> {
    identity.require_admin()?;
    state
        .engine
        .reflection_takeovers()
        .await
        .map(Json)
        .map_err(takeover_error)
}
