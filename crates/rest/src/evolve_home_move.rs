//! Moving the evolve home of a GitHub-connected domain to this server, for an
//! instance admin: the routes on [`Engine`]'s move. The engine holds every
//! rule and words every refusal, and nothing but one line of the MANIFEST
//! changes.
//!
//! A start answers once its first step is saved. The client follows the step
//! with the status route.
//!
//! [`Engine`]: crate::engine::Engine

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::auth::Identity;
use super::reflection_takeover::{actor, takeover_error};
use super::{ApiError, ApiJson, ApiPath, ProblemDetail, RestState, refuse_read_only};

/// Where a move stands.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[expect(dead_code, reason = "a schema type only")]
pub enum EvolveHomeStep {
    /// No move ran here, or the home moved on since the last one.
    None,
    /// The new home goes to GitHub, or is there and not pulled yet.
    ChangingHome,
    /// The new home waits in the pull request `number`.
    WaitingMerge,
    /// This server is the evolve home.
    Done,
    /// It ended with nothing changed here: cancelled, the pull request
    /// closed, or another server became the home (then `last_error` says so).
    Declined,
}

/// Where the move of a domain's evolve home to this server stands. The route
/// passes the engine's answer through unchanged; this names its shape for the
/// generated client.
#[derive(Debug, Serialize, ToSchema)]
pub struct EvolveHomeMove {
    /// `null` when the record of the last move cannot be read; `last_error`
    /// says why, and a new start writes a new one.
    #[schema(required)]
    step: Option<EvolveHomeStep>,
    /// The other server the evolve home moves away from, also while the move
    /// runs. `null` when there is nothing to move.
    #[schema(required)]
    home: Option<String>,
    /// Why no move can start right now, in one sentence.
    #[schema(required)]
    refusal: Option<String>,
    /// The pull request that waits for its merge.
    #[schema(required)]
    number: Option<u64>,
    /// Where a person opens it.
    #[schema(required)]
    url: Option<String>,
    /// The home before the last move.
    #[schema(required)]
    old_home: Option<String>,
    /// Why the last try failed, or what the move waits for.
    #[schema(required)]
    last_error: Option<String>,
    /// When the server tries again, RFC 3339; `null` when that is now, or
    /// when it waits for something else.
    #[schema(required)]
    next_try: Option<String>,
    /// Whether the cancel route has something to cancel: true while the change
    /// is not on the connected branch, as far as this server knows.
    can_cancel: bool,
}

/// One domain whose evolve home this server could become, or becomes.
#[derive(Debug, Serialize, ToSchema)]
pub struct EvolveHomeMoveRow {
    /// The domain.
    domain: String,
    /// The other server, also while the move from it runs.
    home: String,
    /// As in `EvolveHomeMove`.
    #[schema(required)]
    step: Option<EvolveHomeStep>,
    /// Why the evolve home of this domain cannot move right now.
    #[schema(required)]
    refusal: Option<String>,
    /// The pull request that waits for its merge.
    #[schema(required)]
    number: Option<u64>,
    /// Where a person opens it.
    #[schema(required)]
    url: Option<String>,
    /// Why the last try failed, or what the move waits for.
    #[schema(required)]
    last_error: Option<String>,
    /// When the server tries again, RFC 3339.
    #[schema(required)]
    next_try: Option<String>,
    /// Whether the cancel route has something to cancel: true while the change
    /// is not on the connected branch, as far as this server knows.
    can_cancel: bool,
}

/// The answer of `GET /evolve-home/moves`.
#[derive(Debug, Serialize, ToSchema)]
pub struct EvolveHomeMoves {
    /// Sorted by name.
    domains: Vec<EvolveHomeMoveRow>,
}

/// What the admin saw and confirmed.
#[derive(Debug, Deserialize, ToSchema)]
pub struct EvolveHomeMoveBody {
    /// The status's `home`. The start is refused when the MANIFEST on GitHub
    /// names another one by now.
    home: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/evolve-home/move",
    tag = "domains",
    operation_id = "get_evolve_home_move",
    summary = "Where the move of a domain's evolve home to this server stands.",
    description = "Instance admins only. `home` is the other server the \
                   evolve home can move away from. Asks GitHub nothing, \
                   so a client may poll it while `step` is \
                   `changing_home`. Served on a read-only instance.",
    params(("domain" = String, Path, description = "The domain.")),
    responses(
        (
            status = 200,
            description = "The step. `home` is `null` when there is \
                           nothing to move: the domain has no GitHub \
                           repository, no evolve home, or this server is \
                           it. `step` is `null` when the record of the \
                           last move cannot be read; `last_error` says \
                           why.",
            body = EvolveHomeMove,
            example = json!({
                "step": "waiting_merge", "home": "https://old.example.com", "refusal": null,
                "number": 7, "url": "https://github.com/acme/kb/pull/7",
                "old_home": "https://old.example.com", "last_error": null,
                "next_try": "2026-12-28T12:05:00Z", "can_cancel": true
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
            description = "The caller is no instance admin.",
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
pub async fn status(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    identity.require_admin()?;
    state
        .engine
        .evolve_home_move_status(&domain)
        .await
        .map(Json)
        .map_err(takeover_error)
}

#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/evolve-home/move",
    tag = "domains",
    operation_id = "start_evolve_home_move",
    summary = "Make this server the evolve home of a domain.",
    description = "Instance admins only. Writes this server into the \
                   MANIFEST on GitHub as `evolve_home` (a commit, or a \
                   pull request that must be merged) and pulls it. \
                   Nothing else changes; a Reflection stays where it \
                   is.\n\nThe body repeats the `home` of the status, \
                   which the admin confirmed. When the MANIFEST on GitHub \
                   names another one by now, nothing is started and the \
                   answer is a 409.\n\nThe answer comes as soon as the \
                   first step is saved, with `step` at `changing_home`. \
                   The rest goes on in the server, also when the client \
                   goes away. Poll the status route while `step` is \
                   `changing_home`; what fails from here on is in its \
                   `last_error`, and the server tries again by itself. \
                   While a move of this domain runs, a second start \
                   changes nothing and answers the step it is at, except \
                   for one whose change did not reach GitHub: that is \
                   sent again as this admin.",
    params(("domain" = String, Path, description = "The domain.")),
    request_body = EvolveHomeMoveBody,
    responses(
        (
            status = 200,
            description = "It started, or one runs already. The step it \
                           is at now.",
            body = EvolveHomeMove,
            example = json!({
                "step": "changing_home", "home": "https://old.example.com", "refusal": null,
                "number": null, "url": null,
                "old_home": "https://old.example.com", "last_error": null,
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
            description = "The caller is no instance admin, the request \
                           did not echo its CSRF token, or this instance \
                           or the domain is read-only.",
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
            description = "`home` is missing or no string.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "Nothing was started, because GitHub did not \
                           answer as it should; the detail says how.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub limits this server; `Retry-After` says \
                           how long when GitHub names a time.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn start(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<EvolveHomeMoveBody>,
) -> Result<Json<Value>, ApiError> {
    let caller = identity.require_admin()?;
    refuse_read_only(&state)?;
    state
        .engine
        .begin_evolve_home_move(&domain, &body.home, actor(&caller), caller.name())
        .await
        .map(Json)
        .map_err(takeover_error)
}

#[utoipa::path(
    delete,
    path = "/api/v1/domains/{domain}/evolve-home/move",
    tag = "domains",
    operation_id = "cancel_evolve_home_move",
    summary = "Cancel a move of the evolve home that waits for its change on GitHub.",
    description = "Instance admins only. Closes the pull request; nothing \
                   has changed by then. Once the change is on the \
                   connected branch it cannot be cancelled.",
    params(("domain" = String, Path, description = "The domain.")),
    responses(
        (
            status = 200,
            description = "Cancelled; `step` is `declined`.",
            body = EvolveHomeMove,
            example = json!({
                "step": "declined", "home": "https://old.example.com", "refusal": null,
                "number": null, "url": null,
                "old_home": "https://old.example.com", "last_error": null,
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
            description = "The caller is no instance admin, the request \
                           did not echo its CSRF token, or this instance \
                           or the domain is read-only.",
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
            description = "Nothing waits, or the change is on GitHub \
                           already or may be; the detail says which.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "Not cancelled, because GitHub did not answer \
                           as it should; the detail says how.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "GitHub limits this server; `Retry-After` says \
                           how long when GitHub names a time.",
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
        .cancel_evolve_home_move(&domain, actor(&caller), caller.name())
        .await
        .map(Json)
        .map_err(takeover_error)
}

#[utoipa::path(
    get,
    path = "/api/v1/evolve-home/moves",
    tag = "domains",
    operation_id = "list_evolve_home_moves",
    summary = "The domains whose evolve home is another server.",
    description = "Instance admins only. The domains connected to GitHub \
                   whose evolve home is another server, and those whose \
                   move from another server to this one runs. A domain \
                   without an evolve home, or with this server as it, is \
                   not listed. Asks GitHub nothing; start and cancel are \
                   the routes of each domain.",
    responses(
        (
            status = 200,
            description = "One row per domain, sorted by name. A domain \
                           whose evolve home cannot move right now says \
                           why in `refusal`.",
            body = EvolveHomeMoves,
            example = json!({ "domains": [
                {
                    "domain": "eng", "home": "https://old.example.com",
                    "step": "none", "refusal": null, "number": null,
                    "url": null, "last_error": null, "next_try": null,
                    "can_cancel": false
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
        .evolve_home_moves()
        .await
        .map(Json)
        .map_err(takeover_error)
}
