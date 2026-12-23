//! Domain lifecycle (admin): create in any of the three modes, unregister, and
//! the whole of a team domain's origin surface - status, manual pull, the
//! share preview and share, withdrawing a proposal, and reading or resolving
//! one recorded conflict.
//! REST is the untrusted surface of the engine verbs MCP and the CLI already
//! use: names are validated here (an operator typing at the CLI is trusted; a
//! browser is not), and a local domain is always created under the configured
//! domains root - no folder parameter exists on this surface, by design.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

use super::auth::Identity;
use super::auth_store::VisibilityWrite;
use super::{
    ApiError, ApiJson, ApiPath, ApiQuery, Caller, ProblemDetail, RestState, refuse_read_only,
    require_domain_read, require_domain_write,
};
use crate::engine::{EngineError, PreviewCredential, ShareActor, ShareRequest, ShareRun};
use crate::review::{FoldChoice, ReviewModeConfirm};
use crate::scope::DomainRight;
use crystalline_engine::params::Readers as EngineReaders;
use crystalline_remote::ops::DiscardTarget;

/// The caller, when they may drive this instance's share surfaces - the status
/// report, the preview, the share, a withdrawal, and reading or resolving a
/// conflict, the six routes that act on or describe the team's repository.
///
/// Two of them are reads gated with the writes rather than with the plain
/// admin reads beside them, and both for the same reason. The conflict READ:
/// whoever may settle a conflict has to see the three sides they are choosing
/// between, so splitting the pair would leave an editor resolving blind. The
/// STATUS: it is the report every share surface is drawn from - the open
/// layers, who authored them, what is wedged - so an editor who may share and
/// may not read it would be sharing into a card they cannot see.
///
/// On a domain GitHub governs, the six domain routes go through
/// [`require_share_role_on`] instead, where the GitHub role decides (R27).
///
/// The rule itself lives on [`Identity::may_share`], which the `/auth/me`
/// probe reads too, so what a client draws and what these routes serve can
/// never disagree. This wrapper is the local reading of the instance's mode,
/// which is deliberately taken LIVE on every call: a `configure` that flips
/// `github.share_identity` opens or closes these surfaces at the next request
/// rather than at the next restart.
fn require_share_role(state: &RestState, identity: &Identity) -> Result<Caller, ApiError> {
    identity.may_share(state.engine.share_identity_mode())
}

/// [`require_share_role`] for the share surfaces of one domain. On a domain
/// GitHub governs the share follows the same right as a save (R27): the
/// GitHub role and the write list decide through `require_domain_write`,
/// whatever the instance role and the share mode say, and the engine's own
/// checks on the share stay as they are. Only an instance admin keeps the role
/// gate there. Personal mode lets every instance editor past the role gate, and
/// that must not let one past GitHub's answer on a governed domain. A caller
/// the role gate refused and that also fails that gets the share role's own
/// refusal, so a governed domain it may not see answers as every other domain
/// does here.
pub(crate) async fn require_share_role_on(
    state: &RestState,
    identity: &Identity,
    domain: &str,
) -> Result<Caller, ApiError> {
    let role = require_share_role(state, identity);
    if !state.access.governs(domain) {
        return role;
    }
    match role {
        Ok(caller) if identity.require_admin().is_ok() => Ok(caller),
        Ok(_) => crate::require_domain_write(state, identity, domain).await,
        // The refusal that names the link comes only after the domain was found
        // readable, so it says nothing about a domain the caller may not see.
        Err(e) if e.status == axum::http::StatusCode::FORBIDDEN => {
            crate::require_domain_write(state, identity, domain)
                .await
                .map_err(|refused| {
                    if refused.detail == crate::LINK_GITHUB_TO_WRITE {
                        refused
                    } else {
                        e
                    }
                })
        }
        Err(e) => Err(e),
    }
}

/// What a status route leaves out of the `connection` block for a non-admin: see
/// [`crate::engine::leave_out_for_non_admin`].
fn connection_for(identity: &Identity, mut connection: Value) -> Value {
    if identity.require_admin().is_err() {
        crate::engine::leave_out_for_non_admin(&mut connection);
    }
    connection
}

/// Whether this caller may start a pull of `domain` by hand: an instance
/// admin, or an account whose right on the domain is
/// [`DomainRight::Manage`] or above (its manager or owner, and on a domain
/// GitHub governs a GitHub maintainer or admin). Everybody else waits for
/// the server's own schedule: a pull spends this instance's GitHub quota.
pub(crate) async fn may_pull(state: &RestState, identity: &Identity, domain: &str) -> bool {
    matches!(pull_right(state, identity, domain).await, Ok(None))
}

/// The caller's right on `domain` when it is too low to start a pull, `None`
/// when the caller may pull (see [`may_pull`]). The admin answer comes first,
/// so an admin whose write list leaves the domain out still pulls, as before.
async fn pull_right(
    state: &RestState,
    identity: &Identity,
    domain: &str,
) -> Result<Option<DomainRight>, ApiError> {
    if identity.require_admin().is_ok() {
        return Ok(None);
    }
    let right = state
        .access
        .right(&identity.scope(), domain)
        .await
        .map_err(|e| ApiError::hidden(format!("this domain's membership is unreadable: {e:#}")))?;
    Ok((right < DomainRight::Manage).then_some(right))
}

/// Refuse a share surface that changes something (the preview, the share,
/// a withdrawal, a conflict resolution) on a domain whose GitHub repository
/// is archived: read-only for everyone on a governed domain, an instance
/// admin included. The reads beside them (the status and a conflict's
/// sides) stay open, since reading still works. A daemon with no resolver
/// governs nothing and skips this; GitHub refuses the push anyway.
/// Screened first, so a domain the caller may not see is never named.
pub(crate) async fn refuse_archived_share(
    state: &RestState,
    identity: &Identity,
    domain: &str,
) -> Result<(), ApiError> {
    if let Some(repo) = state.engine.github_archived_repo(domain) {
        state
            .engine
            .require_domain(domain, &identity.scope())
            .await?;
        return Err(
            EngineError::DomainReadOnly(crate::engine::archived_sentence(domain, &repo)).into(),
        );
    }
    Ok(())
}

/// The account a request is being served as, or `None` for the anonymous
/// viewer, which has no account to attribute anybody's work to.
///
/// The gate on `owned_changes`: without a session account there is no question
/// to answer, and the routes send `null` rather than a zero that would read as
/// "none of this is yours".
fn session_account(caller: &Caller) -> Option<&str> {
    match caller {
        Caller::Account(user) => Some(user.name.as_str()),
        Caller::Anonymous => None,
    }
}

/// How many of one team domain's unshared substantive changes this session's
/// account last wrote, as a JSON number, or `null` when nobody can be asked
/// about: no session account, or a domain whose origin state cannot be read.
///
/// Costs one walk of the domain root, the same walk the status read beside it
/// already performed. Deliberate: the alternative is threading a change list
/// out through an aggregate report that carries counts on purpose.
async fn owned_changes(state: &RestState, domain: &str, caller: &Caller) -> Value {
    let Some(account) = session_account(caller) else {
        return Value::Null;
    };
    state
        .engine
        .owned_local_changes(domain, account)
        .await
        .map(Value::from)
        .unwrap_or(Value::Null)
}

/// What `POST /domains` takes: a mode and whatever that mode needs.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "A domain to register. `mode` picks which of the three \
                        kinds is meant, and every other field belongs to one \
                        of them: a field that does not apply to the mode \
                        asked for is refused rather than ignored.")]
pub struct CreateDomainBody {
    /// local | virtual | github
    #[schema(example = "local")]
    pub mode: String,
    /// The domain name. Required for local and virtual; optional for github
    /// (defaults to the repository name). A local domain always lands at
    /// <domains_root>/<name>; there is no folder parameter on this surface.
    #[serde(default)]
    #[schema(example = "notes")]
    pub name: Option<String>,
    /// owner/name; github mode only.
    #[serde(default)]
    #[schema(example = "acme/knowledge")]
    pub repo: Option<String>,
    /// Branch to track; github mode only, defaults to the repo default.
    #[serde(default)]
    #[schema(example = "main")]
    pub branch: Option<String>,
    /// Subfolder within the repository; github mode only.
    #[serde(default)]
    #[schema(example = "domains/eng")]
    pub path: Option<String>,
    /// Register the domain private, owned by the calling account. Applies to
    /// every mode; defaults to false, which is a domain the whole instance
    /// shares.
    #[serde(default)]
    #[schema(example = false)]
    pub private: bool,
    /// Who may read a team domain on an instance with a GitHub App:
    /// `shared` (everyone signed in) or `private` (only people with access
    /// on GitHub). github mode only. Required there when an App is
    /// configured, since access then follows GitHub and is never defaulted;
    /// `private: true` answers `private`. Ignored, with a note in the
    /// report, without an App.
    #[serde(default)]
    pub readers: Option<Readers>,
    /// A connected server: this surface never routes to one, so a body that
    /// names it is refused (Task 15). Kept out of the schema.
    #[serde(default)]
    #[schema(ignore)]
    pub server: Option<String>,
}

/// Who may read a team domain on an instance with a GitHub App: `shared`
/// (everyone signed in) or `private` (only people with access on GitHub).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Readers {
    /// Everyone signed in reads it.
    Shared,
    /// Only people with access to the repository on GitHub read it.
    Private,
}

impl From<Readers> for EngineReaders {
    fn from(readers: Readers) -> EngineReaders {
        match readers {
            Readers::Shared => EngineReaders::Shared,
            Readers::Private => EngineReaders::Private,
        }
    }
}

/// `POST /domains` - register a domain: a local folder under the server's
/// domains root, a database-backed virtual one, or a GitHub team domain.
///
/// The local mode is deliberately NAME-ONLY. A browser client cannot name a
/// folder on the server, so the only path this surface can produce is
/// `<domains_root>/<name>`, and traversal is closed by construction rather
/// than by sanitizing a path: the engine checks the name is one plain segment
/// (`crystalline_core::config::registration::validate_domain_name`, the rule
/// every surface shares) before it joins it under the configured root.
/// An operator who does need a specific folder has the `crystalline` CLI,
/// which is trusted in a way an HTTP body is not.
///
/// The github mode pre-checks readiness and refuses with a 409 pointing at
/// the settings screen when no credential is on file, rather than letting the
/// engine fail deep inside a download. It is a SYNCHRONOUS registration: the
/// repository is fetched and indexed inside this request, so a large team
/// repository holds the response open. That is accepted for this slice; a
/// progress surface over `origin_add_with_progress` is a follow-up.
#[utoipa::path(
    post,
    path = "/api/v1/domains",
    tag = "domains",
    operation_id = "create_domain",
    summary = "Register a domain: local, virtual or a GitHub team domain.",
    description = "Admin only. A local domain is name-only and always lands \
                   at `<domains_root>/<name>` on the server, so no request \
                   can place a folder anywhere else; a virtual domain lives \
                   in the database; a team domain needs a GitHub connection \
                   and downloads the repository inside this request, which \
                   can take a while for a large one.",
    request_body = CreateDomainBody,
    responses(
        (
            status = 201,
            description = "The engine's own registration report, unchanged. \
                           Its shape follows the mode: a local domain reports \
                           where it landed, a virtual one reports that it was \
                           registered, a team domain reports what was fetched.",
            body = Object,
            example = json!({
                "domain": "notes",
                "root": "/Users/ada/.crystalline/notes",
                "kind": "file",
                "manifest_created": true,
                "adopted": false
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
            description = "The caller is not an admin, the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled \
                           account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The name is taken by another domain, the name already \
                           carries a private-domain record owned by another \
                           account (the detail names the owner and the route \
                           that hands it over), or mode `github` was asked for \
                           on an instance with no GitHub connection - the \
                           detail says where to make one.",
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
            description = "An unknown mode, no name for a local or virtual \
                           domain (github alone may omit it), a name that \
                           could escape the domains root, a github `repo` \
                           that is not owner/name or a `path` that is \
                           absolute or holds a `..` segment, a field \
                           that does not belong to the mode asked for, a \
                           `readers` that is neither shared nor private or \
                           that contradicts `private`, or a team domain \
                           without `readers` on an instance with a GitHub \
                           App.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn create(
    State(state): State<RestState>,
    identity: Identity,
    ApiJson(body): ApiJson<CreateDomainBody>,
) -> Result<Response, ApiError> {
    let caller = identity.require_admin()?;
    refuse_read_only(&state)?;
    if body.server.is_some() {
        return Err(ApiError::unprocessable(
            crystalline_remote::SERVER_NOT_ROUTED,
        ));
    }
    // Serialized against a concurrent unregister of the same name: see
    // [`RestState::domain_admin`] for the engine-level race this closes.
    let _admin = state.domain_admin().await;
    let report = match body.mode.as_str() {
        "local" => {
            // Trimmed here, the one surface that accepts padded input; the
            // engine checks what is left, with the message every surface uses.
            let name = body.name.as_deref().unwrap_or_default().trim();
            require_absent(&body.repo, "repo", "local")?;
            require_absent(&body.branch, "branch", "local")?;
            require_absent(&body.path, "path", "local")?;
            require_no_readers(&body, "local")?;
            state
                .engine
                .domain_add_local_as(Some(name), None, &identity.scope())
                .await
        }
        "virtual" => {
            let name = body.name.as_deref().unwrap_or_default().trim();
            require_absent(&body.repo, "repo", "virtual")?;
            require_absent(&body.branch, "branch", "virtual")?;
            require_absent(&body.path, "path", "virtual")?;
            require_no_readers(&body, "virtual")?;
            state
                .engine
                .domain_add_virtual_as(name, &identity.scope())
                .await
        }
        "github" => {
            let repo = body
                .repo
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .ok_or_else(|| {
                    ApiError::unprocessable("a team domain requires repo as owner/name")
                })?;
            validate_github_repo(repo)?;
            if let Some(path) = body.path.as_deref() {
                validate_github_path(path)?;
            }
            let readers = github_readers(&body, || state.engine.github_app_configured())?;
            // The TRIMMED name, and it has to be the one that travels on:
            // `origin_add` uses what it is handed verbatim as the config key
            // and as the folder segment under the domains root, so passing
            // the raw body field would register a domain named "\tnotes "
            // and create a folder to match - exactly what the trim here
            // prevents; the engine then checks the name like every other
            // surface.
            let name = body.name.as_deref().map(str::trim);
            // Checked here rather than left to the engine: without a
            // connection the registration cannot work at all, and this way
            // the refusal names the screen that fixes it instead of arriving
            // as a generic remote failure.
            if !state.engine.github_ready().await {
                return Err(github_not_ready_conflict());
            }
            state
                .engine
                .origin_add_with_progress_as(
                    repo,
                    name,
                    body.path.as_deref(),
                    body.branch.as_deref(),
                    // Never from this surface: a team domain lands under the
                    // domains root like a local one, for the same reason.
                    None,
                    readers,
                    None,
                    &identity.scope(),
                )
                .await
        }
        other => {
            return Err(ApiError::unprocessable(format!(
                "mode must be local, virtual or github, got '{other}'"
            )));
        }
    };
    match report {
        Ok(report) => {
            // A connect that recorded who may read the domain (its access
            // follows GitHub) has already made it private when asked; its
            // owner record is never read, so there is nothing left to close.
            if body.private && report.get("readers").is_none() {
                close_new_domain(&state, &report, caller.name()).await?;
            }
            Ok((StatusCode::CREATED, Json(report)).into_response())
        }
        // A taken name (or an already-registered folder) is a conflict on
        // this surface, as on engram create; the generic From keeps 422 for
        // MCP's classification.
        Err(EngineError::Conflict(detail)) => Err(ApiError::conflict(detail)),
        Err(e) => Err(e.into()),
    }
}

/// `readers` on a mode that is not github: a 422 naming the field, the way
/// [`require_absent`] answers the other github-only fields.
fn require_no_readers(body: &CreateDomainBody, mode: &str) -> Result<(), ApiError> {
    match body.readers {
        Some(_) => Err(ApiError::unprocessable(format!(
            "readers does not apply to a {mode} domain"
        ))),
        None => Ok(()),
    }
}

/// The `readers` a github-mode create passes on: the body's own, else
/// `private` when the body asked for a private domain on an instance with a
/// GitHub App (`app_configured`, asked only then), else none. `shared`
/// beside `private: true` is a 422 naming the field; a value that is
/// neither is refused by the body's own schema.
fn github_readers(
    body: &CreateDomainBody,
    app_configured: impl FnOnce() -> bool,
) -> Result<Option<EngineReaders>, ApiError> {
    match body.readers {
        Some(Readers::Shared) if body.private => Err(ApiError::unprocessable(
            "readers shared and private: true contradict each other; send one of them",
        )),
        Some(readers) => Ok(Some(readers.into())),
        None if body.private && app_configured() => Ok(Some(EngineReaders::Private)),
        None => Ok(None),
    }
}

/// Close a freshly registered domain, naming its creator as the owner.
///
/// The order is the whole point and it is the opposite of the visibility
/// route's: there the domain exists and the acl row is the new thing, here the
/// acl row is written for a domain this request has just registered. Writing
/// it first would mint a record for a name that might never become a domain -
/// the orphan the registry check on `set_visibility` exists to prevent.
///
/// A failure here leaves a REGISTERED domain that is not private, which is
/// visible to everybody - the opposite of what was asked for - so the
/// registration is rolled back rather than left standing, and the error names
/// both halves. Best effort on the rollback itself: if that fails too, the
/// message still says what state the instance is in, which is the one thing an
/// operator needs in order to finish the job by hand.
async fn close_new_domain(state: &RestState, report: &Value, owner: &str) -> Result<(), ApiError> {
    // The engine's own report is the authority on the resulting name: the
    // github mode defaults it from the repository, so the request body cannot
    // be trusted to say what was registered.
    let name = report
        .get("domain")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ApiError::internal(
                "the domain was registered but its report does not name it, so \
                 it could not be made private",
            )
        })?
        .to_string();
    let e = match state.auth.set_domain_visibility(&name, true, owner).await {
        Ok(VisibilityWrite::Written) => return Ok(()),
        // The name already carried a visibility record: a domain that was
        // private under an earlier registration whose records outlived it, or
        // one closed against a name nobody had registered yet. Owned by the
        // caller it is exactly what was asked for.
        Ok(VisibilityWrite::AlreadyPrivate { owner: held }) if held == owner => return Ok(()),
        // Owned by somebody else it is NOT - the domain would be private to a
        // stranger, invisible to the person who just created it - and this
        // write does not take it over. A conflict rather than a fault: the
        // request was understood and is allowed, and nothing about it can be
        // corrected, which is exactly what 409 says and what the sibling
        // routes answer for a name already taken. Admin-only path
        // (`identity.require_admin()` above), and an admin sees every domain,
        // so naming the owner on file discloses nothing.
        //
        // The remedy has to name a route that works in the state THIS branch
        // leaves behind, and the two branches leave different states: rolled
        // back, the registration is undone and PUT /domains/{domain}/owner
        // 404s on a name nobody has registered, so the domain has to be
        // registered again first; not rolled back, the domain is still
        // registered and the owner route works right away.
        Ok(VisibilityWrite::AlreadyPrivate { owner: held }) => {
            let rolled_back = state.engine.domain_remove(&name).await.is_ok();
            return Err(ApiError::conflict(already_private_conflict(
                &name,
                &held,
                rolled_back,
            )));
        }
        Err(e) => e,
    };
    let rolled_back = state.engine.domain_remove(&name).await.is_ok();
    Err(not_made_private(&name, format!("{e:#}"), rolled_back))
}

/// The 500 of a domain whose visibility record could not be written. The
/// store's text goes to the log only; the caller reads what state the
/// domain is in, and the request id to report.
fn not_made_private(name: &str, cause: String, rolled_back: bool) -> ApiError {
    let id = crystalline_engine::request_id::current_id()
        .unwrap_or_else(crystalline_engine::request_id::mint);
    let mut error = ApiError::internal(format!(
        "domain '{name}' could not be made private{} Request id: {id}.",
        if rolled_back {
            "; the registration was rolled back, so nothing was left shared."
        } else {
            "; it is REGISTERED AND SHARED - unregister it or make it private \
             from the `crystalline` CLI on the server."
        }
    ));
    error.cause = Some(cause);
    error
}

/// The 409 body for a private-domain record this write does not take over,
/// worded for the state the rollback above actually leaves rather than for
/// the state before it ran. `name` still carries `held`'s ownership either
/// way, but what a caller can DO about it differs by branch:
///
/// - rolled back: `domain_remove` undid the registration, so `name` is not
///   registered at all any more and `PUT /domains/{domain}/owner` 404s on it
///   (`require_domain_read` needs a registered domain first). The remedy has
///   to register it again before it can hand anything over, which a plain
///   create (no `private`) does without re-triggering this same conflict -
///   the surviving record makes it private to `held` regardless of the flag,
///   which is also why closing it again afterwards is nothing more than
///   confirming what already holds;
/// - not rolled back: `name` is still registered, and the surviving record
///   still makes it private to `held`, so the owner route works right away -
///   no re-registration needed, and nothing here was ever "shared".
fn already_private_conflict(name: &str, held: &str, rolled_back: bool) -> String {
    if rolled_back {
        format!(
            "the name '{name}' already carries a private-domain record owned by '{held}', so it \
             was not made yours, and the registration was rolled back: '{name}' is not \
             registered at all now. Register it again without asking for private (POST \
             /domains), hand the existing record over with: PUT /domains/{{domain}}/owner, then \
             close it with: PUT /domains/{{domain}}/visibility"
        )
    } else {
        format!(
            "the name '{name}' already carries a private-domain record owned by '{held}', so it \
             was not made yours, and the registration could not be rolled back either: \
             '{name}' is REGISTERED and still privately owned by '{held}'. Hand it over \
             directly with: PUT /domains/{{domain}}/owner"
        )
    }
}

/// A mode-mismatched field is a 422 up front, not silently ignored.
fn require_absent(field: &Option<String>, field_name: &str, mode: &str) -> Result<(), ApiError> {
    match field.as_deref().map(str::trim) {
        Some(v) if !v.is_empty() => Err(ApiError::unprocessable(format!(
            "{field_name} does not apply to a {mode} domain"
        ))),
        _ => Ok(()),
    }
}

/// The query string `DELETE /domains/{domain}` takes.
///
/// One flag, and it exists because this route's principal set widened: it used
/// to be admin-only, and the whole "a virtual domain's engrams go with it"
/// story could be left to whichever client drew the confirmation. A private
/// domain's owner reaches it now, so the rule lives in the engine and this is
/// how a client says the loss was confirmed. Inert on a file or team domain,
/// whose files a removal never touches.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RemoveQuery {
    /// Confirm that a virtual domain's engrams are to be deleted with it.
    /// Required for a virtual domain that holds any; ignored otherwise.
    #[serde(default)]
    #[param(example = true)]
    purge: bool,
    /// Every OTHER actor holding private drafts here, comma separated
    /// (`?end_drafts=ada,bob`). Required when anybody but the caller is
    /// drafting in this domain: unregistering it ends their unshared work for
    /// good, so it is named rather than assumed. The 409 says who, and how many
    /// drafts each of them holds. The caller's own drafts need no naming,
    /// and naming them as well is taken and changes nothing.
    #[serde(default)]
    #[param(example = "ada,bob")]
    end_drafts: Option<String>,
}

/// The actors a removal was told it may end the drafts of, as the query spells
/// them: comma separated, empty entries dropped so a trailing comma is not a
/// nameless actor.
fn named_actors(query: &RemoveQuery) -> Vec<String> {
    query
        .end_drafts
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|actor| !actor.is_empty())
        .map(str::to_string)
        .collect()
}

/// `DELETE /domains/{domain}` - unregister a domain: the registration and the
/// index rows go, the files do not.
///
/// A thin call onto [`crate::Engine::unregister_domain`], which holds the whole
/// of it: who may end a domain, the join fence, the co-editing sweep, the
/// unregistration and the retirement of the domain's visibility and membership
/// records, in that order and for the reasons stated there. This handler used
/// to carry the ordering itself and used to gate the call with `require_admin`;
/// both moved into the engine so this surface and the `remove_domain` MCP tool
/// cannot drift apart.
///
/// Who may call it: an instance admin, or - new here - the owner of a private
/// domain, which is the rule the private-domains design always stated and this
/// route did not implement. A caller who may not SEE the domain is answered 404
/// like anyone naming a domain nobody registered, never 403.
///
/// The response is the engine's report plus `rooms_closed`, so a client can
/// say how many co-editing sessions it just ended.
#[utoipa::path(
    delete,
    path = "/api/v1/domains/{domain}",
    tag = "domains",
    operation_id = "unregister_domain",
    summary = "Unregister a domain. Files on disk are never touched.",
    description = "An instance admin, or a private domain's owner. The \
                   registration and the domain's index rows \
                   go; a file domain's files stay exactly where they are \
                   (re-adding the folder adopts them again), which is what \
                   `files_kept` reports. A virtual domain has no files, so \
                   `files_kept` is false and its engrams are DELETED with it: \
                   that case is refused 409 unless the request carries \
                   `?purge=true`, so a client confirms the loss in words \
                   before it sends. Any open co-editing rooms in the domain \
                   are saved and closed first; `rooms_closed` counts them. A \
                   domain where anybody but the caller holds private drafts is \
                   refused 409 until `end_drafts` names each of them: \
                   unregistering it ends their unshared work and nothing \
                   brings it back.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        RemoveQuery,
    ),
    responses(
        (
            status = 200,
            description = "The engine's own unregistration report, plus the \
                           number of co-editing rooms this call closed.",
            body = Object,
            example = json!({
                "domain": "eng",
                "unregistered": true,
                "files_kept": true,
                "index_cleared": true,
                "rooms_closed": 0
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
            description = "The caller may see the domain and may not end it (an \
                           instance admin can, and so can a private domain's \
                           owner), the request did not echo its CSRF token, \
                           this instance is read-only, or the trusted-header \
                           identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or one this caller may not see.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The domain is defined by an environment variable, \
                           which owns it (unset the variable instead), it \
                           is a virtual domain holding engrams and the \
                           request did not carry `purge=true`, or somebody \
                           other than the caller is drafting here and \
                           `end_drafts` did not name them - the detail says \
                           who, and how many drafts each of them holds.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn remove(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiQuery(query): ApiQuery<RemoveQuery>,
) -> Result<Json<Value>, ApiError> {
    // The role check this route used to make is gone: who may end a domain is
    // the engine's rule now, so this surface and MCP cannot answer it
    // differently. What stays here is the one thing the engine cannot see -
    // that an anonymous identity has no account to be a member of anything, so
    // it is told to log in (401) rather than that it is forbidden (403).
    identity.require_account()?;
    refuse_read_only(&state)?;
    let report = state
        .engine
        .unregister_domain(
            &domain,
            &identity.scope(),
            query.purge,
            &named_actors(&query),
        )
        .await
        .map_err(|e| {
            match e {
                // An env-defined domain cannot be unregistered by anyone but
                // the environment: a conflict on this surface rather than the
                // generic 422, since no version of this request would succeed.
                EngineError::Conflict(detail) => ApiError::conflict(detail),
                other => other.into(),
            }
        })?;
    Ok(Json(report))
}

/// `GET /domains/{domain}/drafts` - who is drafting in this domain and how
/// much.
///
/// The coordination view of a domain that reviews changes: in review mode
/// every write joins its author's own draft, so work can be under way that
/// nobody else can see, and the person answerable for the domain has to be able
/// to ask whether anybody is holding anything before they plan around it.
///
/// **Names and counts, and nothing else.** No path, no permalink, no line of
/// anybody's text. A draft is unshared by definition - its author has not
/// decided it is ready - and a view that leaked what was in it would make the
/// word "private" a promise this does not keep. A deletion counts as an entry
/// like any other draft, because it is unshared work exactly as a new page is.
///
/// Gated exactly as unregistering the domain is - an instance admin, or a
/// private domain's owner - and for the same reason: both are about the domain
/// as a whole rather than about one engram in it. A member is answered 403,
/// which is not a refusal of their own count: that rides on the domain's sync
/// status, where every caller is told what they are holding.
///
/// A pure read, so it is served on a read-only instance, exactly like the sync
/// status beside it. A domain that takes changes directly answers with an empty
/// list rather than a 404: nobody can draft there, so nobody is, and a client
/// asking the same question of every domain gets one shape back.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/drafts",
    tag = "domains",
    operation_id = "get_domain_drafts",
    summary = "Who is drafting in this domain, and how much.",
    description = "An instance admin, or a private domain's owner. In review \
                   mode every write joins its author's own draft, and this is \
                   how the person answerable for the domain learns that \
                   somebody is holding unshared work in it. Names and counts \
                   only - never a path, a permalink or a line of the work \
                   itself - and a deletion counts as an entry like any other \
                   draft. A domain that takes changes directly answers with an \
                   empty list. Your OWN count is in the domain's sync status, \
                   which every caller who can read it gets.",
    params(("domain" = String, Path, description = "The registered domain.")),
    responses(
        (
            status = 200,
            description = "Every actor holding drafts here, by name and count, \
                           ordered by actor. Empty when nobody is. \
                           `actor_display` is the display name of the account \
                           or the agent of the loops, absent when it has none \
                           other than `actor`.",
            body = Object,
            example = json!({ "actors": [{ "actor": "ada", "entries": 3,
                "actor_display": "Ada Lovelace" }] }),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may see the domain and is neither an \
                           instance admin nor its owner, or the \
                           trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or none this caller may see.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn drafts(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    // The same split `remove` makes, for the same reason: who holds a domain is
    // the engine's rule, and the one thing the engine cannot see is that an
    // anonymous identity has no account to be anybody's owner, so it is told to
    // log in (401) rather than that it is forbidden (403).
    identity.require_account()?;
    // No refuse_read_only: a read, like the sync status beside it.
    let mut answer = state
        .engine
        .domain_drafts(&domain, &identity.scope())
        .await?;
    super::display_names::enrich_actors(&state.auth, &mut answer).await;
    Ok(Json(answer))
}

/// One domain's entry out of an aggregate origin report.
///
/// `origin_status` and `origin_update` both answer for a SET of domains -
/// `{ connection, domains: [...], errors: [...] }` - and collect a per-domain
/// failure into `errors` rather than failing the call, so one domain going
/// wrong never aborts the others. Addressed at a single domain in the path,
/// that collected failure IS this request's failure: it becomes a problem
/// detail carrying the engine's own message, never a 200 whose body quietly
/// says the sync did not happen. What comes back is the flat single-domain
/// object the card reads (`repo`, `branch`, `local_changes` and the rest).
fn single_domain(
    mut report: Value,
    domain: &str,
    what: &str,
) -> Result<Map<String, Value>, ApiError> {
    if let Some(Value::Array(domains)) = report.get_mut("domains")
        && let Some(Value::Object(entry)) = domains.first_mut()
    {
        return Ok(std::mem::take(entry));
    }
    let reason = report
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|errors| errors.first())
        .and_then(|error| error.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("the origin reported neither a result nor a reason")
        .to_string();
    Err(ApiError::internal(format!(
        "{what} for '{domain}' failed: {reason}"
    )))
}

/// `GET /domains/{domain}/sync` - where a team domain stands relative to its
/// origin: the repository and branch it tracks, how many local changes are
/// unshared, how many proposals are open, whether it is behind and when it was
/// last checked.
///
/// A pure read, so it is served on a read-only instance (that mirror still has
/// a sync card to show) - the engine documents `origin_status` as allowed
/// there, and the group's ruling is that read_only refuses writes, not reads.
///
/// Gated with the share verbs rather than with the plain admin reads beside
/// it, the same move the conflict READ made and for the same reason: this is
/// the report every share surface is drawn from - which layers are open, who
/// authored them, what is wedged - so whoever may share has to be able to read
/// it, or they would be sharing blind into a card they cannot see. In instance
/// mode that is admin only, byte for byte what it always was. A manager of
/// the domain (see [`may_pull`]) reads it too, in every mode, with
/// `may_share` false: they may start a sync, so they see the card that
/// offers it, and every share verb stays closed to them.
///
/// The report also carries the domain's pull schedule (`may_sync`,
/// `last_result`, `next_due`, `rate_limited_until`), so the card can say when
/// the domain was synced last and when it is synced next, and draw the
/// "Sync now" button only for a caller [`may_pull`] lets start one.
///
/// A domain with no origin answers 404 rather than an empty status: the
/// resource "team sync status" does not exist for a local or virtual domain.
/// A client can therefore treat any 404 here as "show no card" while the
/// detail still says which of the two 404s it got.
///
/// A missing GitHub connection is NOT refused here, and that asymmetry with
/// the pull beside it is deliberate. `Engine::origin_status` is documented to
/// degrade rather than fail - no saved connection means `behind: None` and a
/// connection block reporting `connected: false`, never an error - and this
/// route exists to report state, so it reports that state instead of replacing
/// it with a refusal. A domain registered while connected and later
/// disconnected therefore still renders its card, showing what local state
/// knows and saying the connection is gone. The `connection` block travels out
/// with the flat per-domain report for exactly that reason: without it a card
/// could not tell "not connected" from "offline", since both leave `behind`
/// null.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/sync",
    tag = "domains",
    operation_id = "get_domain_sync_status",
    summary = "Where a team domain stands relative to its GitHub origin.",
    description = "Admin only, or an editor when this instance shares with \
                   personal GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App), or a manager \
                   of the domain in every mode (served with `may_share` \
                   false, since a manager may start a sync but not share): this is the report every share surface is \
                   drawn from, so it is gated with the share verbs rather \
                   than with the plain admin reads. A pure read, served even \
                   on a read-only \
                   instance. Answers 404 for a domain with no origin - only \
                   a GitHub team domain has sync status - so a client can \
                   treat any 404 as `no sync card`. An instance with no \
                   GitHub connection is reported, not refused: the report \
                   comes back from local state with `connection.connected` \
                   false.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    responses(
        (
            status = 200,
            description = "The engine's own status report for this one \
                           domain, plus the mode it is synced in and this \
                           instance's GitHub connection. `local_changes` is \
                           the unshared-work count a client shows as pending, \
                           counting real work only: a refreshed folder listing \
                           (`index.md`) is derived from the engrams beside it \
                           and is never the reason for a share, riding along \
                           with one where the domain's MANIFEST declares \
                           `generated_indexes: shared` and staying on this \
                           machine where it does not. On a stacked chain the \
                           count is taken against the chain tip, so work an \
                           open proposal already carries is not counted as \
                           unshared and the count agrees with the share plan. \
                           `owned_changes` counts how many of \
                           those changes THIS session's account last wrote, by \
                           the changed file's own `generated.by` line - \
                           last-writer provenance, never authorship - so a \
                           surface can say `2 of 5 unshared changes are \
                           yours`. It is null when the request carries no \
                           session account or the domain's origin state cannot \
                           be read, which is a different thing from zero; \
                           `may_share` says whether this caller may share here: \
                           on a domain GitHub governs, an account that may read \
                           the domain gets this report with `may_share` false \
                           when it may not share, so a client can say what is \
                           missing (often only a GitHub link), and a manager \
                           of the domain who may not share gets it with \
                           `may_share` false in every mode. In `connection`, \
                           `share_identity_reason`, `owner_identity` and \
                           `agent_identity` are for an instance admin only; \
                           `probe_error` is set when the live check could not \
                           reach GitHub and the rest of the report came from \
                           local state alone; `connection.connected` is false \
                           when no credential is on file, which is why a \
                           disconnected instance still answers here instead \
                           of refusing. `merged_unconsumed` names, by number, \
                           the proposals a live check found merged upstream \
                           that this domain has not pulled in yet: they stand \
                           in neither proposal list, and the next sync \
                           consumes them. Each proposal record carries \
                           `author_login`, the GitHub login the share that \
                           wrote it acted as - null on records shared before \
                           this was recorded and whenever the acting \
                           credential has no login to name, so a client shows \
                           it where it is present and nothing where it is \
                           not. `sharing` names the domain's policy and \
                           `direct_shares` the commits this machine put \
                           straight on the branch. `direct_refused` is null, \
                           or names the `branch`, the forge's `message`, \
                           `refused_at` and the `line` to show when the \
                           branch refused a direct commit made under the \
                           GitHub login this session's shares go out on; \
                           another login's refusal never shows, nor any on \
                           a domain that opens proposals. Show that line as \
                           given.\n\nFour keys say where the domain's \
                           chain of stacked proposals stands. `stack_number` \
                           is the chain's number on the forge, null when \
                           nothing is stacked. `stack_wedged` lists the \
                           declined layers still carrying open layers above \
                           them, empty when the chain is sound - a client \
                           surfaces those numbers, because a wedged chain \
                           cannot grow until one of them is withdrawn or \
                           reopened. `repair_pending` and \
                           `stack_link_pending` are the two debts a caller \
                           settles by sharing or by checking status again: a \
                           rebuild left half-done, and a chain whose layers \
                           all exist but are not grouped on the forge yet. \
                           All four are always present, quiet rather than \
                           absent off the stacked path, so one reader handles \
                           either path.\n\n`kept_branches` lists share \
                           branches Crystalline keeps upstream instead of \
                           deleting them: a merged, declined or withdrawn \
                           share's branch that an open pull request is based \
                           on or comes from, one whose pull request cannot \
                           move because the target branch no longer exists, \
                           one GitHub refused to delete and a declined or \
                           withdrawn share's branch that a waiting move \
                           still needs. Each entry carries `branch`, \
                           `number`, `onto`, `why` (`merged`, `declined` or \
                           `withdrawn`), `kind` (`base`, `head`, \
                           `target_gone`, `delete_refused` or `awaited`), \
                           `blocked_by` (the pull request in the way, null \
                           when the open pull requests could not be listed \
                           or the delete was refused), `reason` (the forge's \
                           answer, null when there is none) and `message`, \
                           the sentence to show. Always present, empty when \
                           nothing is kept.\n\nOn a domain that reviews changes \
                           three more keys say where the drafts stand. \
                           `my_drafts` counts this account's own draft \
                           changes, `drafts` counts every actor's (with \
                           `actor_display`, the display name of the account \
                           or the agent of the loops, when it has one other \
                           than its name), and \
                           `out_of_band` names the changed files in the folder \
                           the team reviewed that no draft accounts for - work \
                           written past review mode, which a client surfaces \
                           because sharing carries it along. All three are \
                           absent on a domain that takes changes directly.\n\n\
                           `share_running` is true while a share of the domain \
                           runs: the status is then read from local state at \
                           once, without asking the forge. It is absent \
                           otherwise.\n\nFour keys say when the domain is \
                           pulled. `may_sync` is true when this caller may \
                           start a pull with `POST /domains/{domain}/sync` (an \
                           instance admin or a manager of the domain). \
                           `last_result` is how the last pull went, the \
                           server's own or one started by hand: \
                           `{ outcome: \"up_to_date\" }`, `{ outcome: \
                           \"applied\", applied, conflicts }` or `{ outcome: \
                           \"error\", error }`, where `error` is left out for \
                           a caller with `may_sync` false; null before the \
                           first pull since the server started. `next_due` is \
                           when the server pulls the domain next, and \
                           `rate_limited_until` until when GitHub's rate \
                           limit holds every pull; both null when not known \
                           or not set.",
            body = Object,
            example = json!({
                "domain": "eng",
                "mode": "github",
                "repo": "acme/knowledge",
                "branch": "main",
                "base_commit": "9f3c1a2",
                "behind": false,
                "local_changes": 2,
                "owned_changes": 1,
                "may_sync": true,
                "last_result": { "outcome": "up_to_date" },
                "next_due": "2026-12-17T10:05:00Z",
                "rate_limited_until": null,
                "open_proposals": [],
                "declined_proposals": [],
                "merged_unconsumed": [],
                "conflicts": [],
                "last_checked": "2026-08-10T08:00:00Z",
                "probe_error": null,
                "stack_number": 42,
                "stack_wedged": [],
                "repair_pending": false,
                "stack_link_pending": false,
                "kept_branches": [{
                    "branch": "crystalline/share-7",
                    "number": 7,
                    "onto": "main",
                    "why": "merged",
                    "kind": "base",
                    "blocked_by": 12,
                    "reason": "GitHub returned an unexpected answer (status 422): Cannot change the base branch because the pull request is part of a stack.",
                    "message": "Branch crystalline/share-7 is kept: pull request #12 is based on it and could not be moved to main. The next sync tries again."
                }],
                "connection": { "connected": true, "user": "octo", "token_store": "keychain" }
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
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), or the \
                           trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or a domain with no team origin.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "GitHub is switched off on this instance, so no \
                           origin can be reached - the detail says where to \
                           turn it on. A missing connection is NOT refused \
                           here: the report comes back with \
                           `connection.connected` false instead.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn sync_status(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    // The share verbs' own gate: whoever may share reads the report they would
    // be sharing into, and so does whoever may start a sync. See the doc
    // comment. On a domain GitHub governs an account
    // that may read the domain reads it too, with `may_share` false, so a share
    // dialog can say what is missing: often only a GitHub link. Every share verb
    // stays closed to it. Where GitHub does not govern, nothing changes.
    // A manager of the domain reads it too, in every mode, also with
    // `may_share` false: they may start a sync (see [`may_pull`]), so the card
    // that offers it is theirs to see. Asked only after the share gate refused,
    // and a domain the caller may not see is no manager's, so its refusal
    // stays the share gate's own.
    let (caller, may_share) = match require_share_role_on(&state, &identity, &domain).await {
        Ok(caller) => (caller, true),
        Err(e)
            if e.status == StatusCode::FORBIDDEN
                && (state.access.governs(&domain)
                    || may_pull(&state, &identity, &domain).await) =>
        {
            let Ok(account) = identity.require_account() else {
                return Err(e);
            };
            if require_domain_read(&state, &identity, &domain)
                .await
                .is_err()
            {
                return Err(e);
            }
            (Caller::Account(account), false)
        }
        Err(e) => return Err(e),
    };
    // No refuse_read_only: this is a read. See the doc comment.
    // No connection check either: this route reports the connection rather
    // than refusing over it. See the doc comment.
    // A domain the caller may not see is refused as one nobody registered,
    // before anything about its origin is read. The share role is not the
    // admin role in every mode - with `github.share_identity = personal` an
    // instance editor reaches these routes - so this is a real gate here
    // rather than a no-op over an admin.
    require_domain_read(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Missing)?;
    let aggregate = state
        .engine
        .origin_status(Some(&domain), false, false, &identity.scope())
        .await?;
    // Lifted before `single_domain` takes the per-domain entry, which is all
    // that survives of the aggregate.
    let connection = aggregate.get("connection").cloned();
    let mut report = single_domain(aggregate, &domain, "reading the origin status")?;
    // The engine's per-domain report already names the domain; the mode is
    // this surface's own, since a client that sees a sync card has to know
    // which kind of origin it is looking at.
    report.insert("mode".to_string(), Value::from("github"));
    // How much of the waiting work is this session's own, so a share surface
    // can say "2 of 5 unshared changes are yours" rather than only how much is
    // waiting. Always present, `null` when nobody can be asked about.
    report.insert(
        "owned_changes".to_string(),
        owned_changes(&state, &domain, &caller).await,
    );
    // The connection rides along so a card can say WHY a degraded report is
    // degraded: `connected: false` is "connect GitHub", while a set
    // `probe_error` on a connected instance is "could not reach it".
    if let Some(connection) = connection {
        report.insert(
            "connection".to_string(),
            connection_for(&identity, connection),
        );
    }
    report.insert("may_share".to_string(), Value::from(may_share));
    // The card's schedule: whether this caller may start a pull by hand, when
    // the domain was pulled last and how it went, and when the server pulls it
    // next. Read by the registered name the report carries, since the path may
    // be an alias.
    let may_sync = may_pull(&state, &identity, &domain).await;
    let name = report
        .get("domain")
        .and_then(Value::as_str)
        .unwrap_or(&domain)
        .to_string();
    let schedule = state.engine.origin_schedule(&name, &identity.scope());
    let mut last_result = schedule.last_result;
    if !may_sync && let Some(Value::Object(outcome)) = last_result.as_mut() {
        // Why a pull failed is for whoever may start the next one; everybody
        // else sees only that it failed.
        outcome.remove("error");
    }
    report.insert("may_sync".to_string(), Value::from(may_sync));
    report.insert(
        "next_due".to_string(),
        schedule
            .next_due
            .map_or(Value::Null, crystalline_core::time::serde::stamp_json),
    );
    report.insert(
        "last_result".to_string(),
        last_result.unwrap_or(Value::Null),
    );
    report.insert(
        "rate_limited_until".to_string(),
        schedule
            .rate_limited_until
            .map_or(Value::Null, crystalline_core::time::serde::stamp_json),
    );
    let mut report = Value::Object(report);
    super::display_names::enrich_actors(&state.auth, &mut report).await;
    Ok(Json(report))
}

/// `GET /sync` - the instance-wide sync summary: this machine's GitHub
/// connection and, per team domain, how much unshared work it holds and how
/// many proposals and conflicts are open.
///
/// One call rather than a request per domain, because the caller is a top-bar
/// share action: it has to know whether ANY team domain has something to share
/// before it can decide to render itself at all, and then which domains to
/// offer in its picker.
///
/// Counts, not records. [`sync_status`] beside it answers with the full
/// per-domain report (every open proposal's record, every conflict) because it
/// draws a card; this feeds a button and a picker, so each entry carries the
/// same counted shape [`crate::origin::origin_poll_status_json`] gives the
/// offline `status` overview - minus the poller's `next_due` and `last_result`,
/// which belong to a schedule view and not to a share decision.
///
/// Read-only instances are served (a pure read, exactly like [`sync_status`]),
/// and a missing GitHub CONNECTION is reported rather than refused, for the
/// same reason: `connection.connected` false is what lets the button say
/// "connect GitHub" instead of going quiet. GitHub switched OFF is the one
/// refusal, and it is the shared 409 rather than the engine's bare 422, so the
/// caller has a sentence to show.
///
/// A domain whose own status read fails does not take the summary down with
/// it: `origin_status` collects that failure into `errors` and answers with
/// every domain that did report.
///
/// Guarded by [`require_share_role`], the same predicate [`sync_status`] uses
/// and for the same reason: this read is what the top-bar share action asks
/// before it draws itself, so a session that may share and cannot read it is a
/// session offered the share cards on a domain's home and no way into them
/// from anywhere else. In `instance` mode the predicate IS `require_admin`, so
/// nothing about that mode moves.
#[utoipa::path(
    get,
    path = "/api/v1/sync",
    tag = "domains",
    operation_id = "get_sync_summary",
    summary = "Where every team domain on this instance stands, in counts.",
    description = "Admin only, or an editor when this instance shares with \
                   personal GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App): this is what a share action reads before it \
                   draws itself, so it is gated with the share verbs rather \
                   than with the plain admin reads. One instance-wide answer \
                   to `does anything \
                   have something to share?`: the GitHub connection plus, per \
                   team domain, its repository, when it was last checked and \
                   the counts a share action needs - unshared local changes, \
                   open and declined proposals, waiting conflicts - and \
                   whether its chain of stacked proposals is healthy. A pure \
                   read, served even on a read-only instance. An instance \
                   with no GitHub connection is reported, not refused, and an \
                   instance with no team domain answers an empty list. Use \
                   `GET /domains/{domain}/sync` for one domain's full report.",
    responses(
        (
            status = 200,
            description = "The connection block, one counted entry per team \
                           domain, and the domains whose own status read \
                           failed. `local_changes` is the unshared-work count \
                           a share action shows as pending, real work only: a \
                           refreshed folder listing (`index.md`) never makes \
                           a share worth offering, and rides along with one \
                           only where the domain shares its listings. On a \
                           stacked chain the count is taken against the chain \
                           tip, so work an open proposal already carries is \
                           not counted as unshared and the count agrees with \
                           the share plan. \
                           `owned_changes` is how many of that domain's \
                           changes this session's account last wrote, by the \
                           file's own `generated.by` line, or null when there \
                           is nobody to ask about - the pairing a picker row \
                           draws. `open_proposals`, `declined_proposals` and \
                           `conflicts` are counts here rather than the \
                           records the per-domain route returns, and \
                           `conflicts` counts the folder's conflicts only: \
                           your own draft conflicts in a domain that reviews \
                           changes are listed by `GET \
                           /domains/{domain}/drafts/conflicts`. `errors` \
                           holds one entry per domain that could not be read \
                           at all, so a single broken domain never blanks the \
                           summary.\n\nThree chain-health keys ride along, \
                           because a picker has to know which domains it can \
                           actually offer: `stack_wedged` names the declined \
                           layers still carrying open layers above them (empty \
                           when the chain is sound, and the one stack fact a \
                           picker must not hide, since a wedged chain cannot \
                           grow), and `repair_pending` and \
                           `stack_link_pending` say whether the chain is \
                           mid-repair or not yet grouped on the forge. Where a \
                           domain sits IN its chain - `stack_number` and \
                           `stack_position` - is detail rather than a \
                           decision, so it stays on `GET \
                           /domains/{domain}/sync` and out of this row.",
            body = Object,
            example = json!({
                "connection": { "connected": true, "user": "octo", "token_store": "keychain" },
                "domains": [{
                    "domain": "eng",
                    "mode": "github",
                    "repo": "acme/knowledge",
                    "branch": "main",
                    "last_checked": "2026-08-10T08:00:00Z",
                    "open_proposals": 1,
                    "declined_proposals": 0,
                    "conflicts": 0,
                    "local_changes": 2,
                    "owned_changes": 1,
                    "stack_wedged": [],
                    "repair_pending": false,
                    "stack_link_pending": false
                }],
                "errors": []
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
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App), or the \
                           trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "GitHub is switched off on this instance, so no \
                           origin can be reached - the detail says where to \
                           turn it on. A missing connection is NOT refused \
                           here: the summary comes back with \
                           `connection.connected` false instead.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn sync_summary(
    State(state): State<RestState>,
    identity: Identity,
) -> Result<Json<Value>, ApiError> {
    let caller = require_share_role(&state, &identity)?;
    // No refuse_read_only, and no connection check: see the doc comment, and
    // [`sync_status`], which makes both calls the same way.
    if !state.engine.github_enabled() {
        return Err(github_off_conflict());
    }
    let aggregate = state
        .engine
        .origin_status(None, false, false, &identity.scope())
        .await?;
    // This one route enumerates domains rather than addressing one, and a team
    // domain the caller may not see must be absent from the rows AND from the
    // errors - a failure naming a domain would name it just as well as a
    // success. `origin_status` now takes the caller's scope and skips those
    // domains before it probes anything, so nothing is fetched for a domain
    // nobody may read and the aggregate arrives already narrowed. (The ctl and
    // stdio paths are the machine owner and pass `Scope::Unrestricted`, which
    // is what they always were.)
    //
    // The filter below therefore has nothing left to remove on any input this
    // route can produce. It stays as belt and braces: it is the last thing
    // between a regression in the engine sweep and a private domain's name in
    // a response, and it costs one pass over a short array.
    let hidden = state
        .engine
        .hidden_domains(&identity.scope())
        .await?
        .unwrap_or_default();
    let visible = |entry: &Value| {
        entry
            .get("domain")
            .and_then(Value::as_str)
            .is_none_or(|name| !hidden.contains(name))
    };
    let mut domains: Vec<Value> = Vec::new();
    for entry in aggregate
        .get("domains")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|entry| visible(entry))
    {
        // Per row rather than per request: the picker offers one domain at a
        // time, so the count that decides which row a reader recognizes as
        // their own has to be that domain's.
        let owned = match entry.get("domain").and_then(Value::as_str) {
            Some(domain) => owned_changes(&state, domain, &caller).await,
            None => Value::Null,
        };
        domains.push(summarize_origin_domain(entry, owned));
    }
    Ok(Json(serde_json::json!({
        "connection": connection_for(
            &identity,
            aggregate.get("connection").cloned().unwrap_or(Value::Null),
        ),
        "domains": domains,
        "errors": aggregate
            .get("errors")
            .and_then(Value::as_array)
            .map(|errors| {
                errors
                    .iter()
                    .filter(|e| visible(e))
                    .cloned()
                    .collect::<Vec<Value>>()
            })
            .unwrap_or_default(),
    })))
}

/// Condenses one entry of `origin_status`'s aggregate into [`sync_summary`]'s
/// row: the three record arrays become their lengths and everything a detail
/// view alone needs (the base commit, the skipped-large list, the probe error)
/// is dropped, leaving the counted shape plus the `mode` this surface adds the
/// way [`sync_status`] does.
///
/// Three of the four chain keys survive the condensing, and the line drawn is
/// "can the caller act on it here?". `stack_wedged` decides whether the picker
/// can offer the domain at all - a chain held by a declined layer cannot grow,
/// and the numbers it lists are what a caller withdraws or reopens - while
/// `repair_pending` and `stack_link_pending` are debts the next share settles,
/// so a row that hid them would let a client call a mid-repair chain healthy.
/// `stack_number` and `stack_position` are dropped with the rest of the
/// detail: where a domain sits in its chain says nothing about whether to
/// offer it, and the per-domain route is one request away for the client that
/// wants to draw it.
///
/// Reads the aggregate's JSON rather than the `OriginStatusReport` behind it
/// because that report never leaves the engine: `origin_status` is the one
/// call that probes, degrades offline and collects per-domain failures, and
/// re-implementing it here to keep a struct would be a second copy of exactly
/// the part worth having only once.
fn summarize_origin_domain(entry: &Value, owned: Value) -> Value {
    let field = |key: &str| entry.get(key).cloned().unwrap_or(Value::Null);
    let count = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0)
    };
    serde_json::json!({
        "domain": field("domain"),
        // This surface's own, like the per-domain route's: a picker has to
        // know which kind of origin it is offering.
        "mode": "github",
        "repo": field("repo"),
        "branch": field("branch"),
        "last_checked": field("last_checked"),
        "open_proposals": count("open_proposals"),
        "declined_proposals": count("declined_proposals"),
        // The folder's conflicts only. In a reviewing domain the status also
        // lists the caller's own draft conflicts (`draft: true`); those are
        // settled from the domain page through the draft routes, and a count
        // here would offer a row whose conflict the sync card does not show.
        "conflicts": entry
            .get("conflicts")
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .filter(|c| c.get("draft").and_then(Value::as_bool) != Some(true))
                    .count()
            })
            .unwrap_or(0),
        "local_changes": field("local_changes"),
        // Not the engine's, but the route's own, computed for the session that
        // asked: how much of this domain's waiting work that account last
        // wrote. Null when there is nobody to ask about.
        "owned_changes": owned,
        // Whole lists rather than counts, exactly as the engine reports them:
        // a wedged layer is named by number because that number is what the
        // caller withdraws or reopens.
        "stack_wedged": field("stack_wedged"),
        "repair_pending": field("repair_pending"),
        "stack_link_pending": field("stack_link_pending"),
    })
}

/// `POST /domains/{domain}/sync` - pull this domain's origin now, rather than
/// waiting for the daemon's next poll.
///
/// Open to an instance admin and to a manager of the domain ([`may_pull`]),
/// nobody else: a pull spends this instance's GitHub quota, and the server
/// pulls every team domain on its own schedule anyway. The outcome is kept as
/// the domain's last result, which the status read beside it shows.
///
/// The pull writes: it applies what the origin has to this instance's copy, so
/// a read-only instance refuses it even though the status read beside it is
/// served.
///
/// A domain with no origin is a 409 rather than the GET's 404: the resource
/// addressed here is the ACTION, which exists on every domain path, and the
/// server state is what refuses it. That asymmetry is deliberate - a client
/// hides the card on a 404 and shows the reason on a 409.
///
/// A missing GitHub connection is a 409 here and only here. The pull cannot
/// degrade the way the status read beside it does: with no credential it has
/// nothing to pull WITH, and left to travel it comes back as the remote's own
/// "no such repository", which sends the reader hunting for a repository
/// problem that does not exist. Refusing up front names the connection and the
/// screen that fixes it, and a missing repository keeps the remote's own
/// `RemoteError::RepoNotFound` to itself, so the two read differently.
/// [`sync_status`] deliberately does NOT share this check.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/sync",
    tag = "domains",
    operation_id = "sync_domain",
    summary = "Pull a team domain's origin now.",
    description = "Instance admins and managers of the domain (its manager \
                   or owner, and on a domain GitHub governs a GitHub \
                   maintainer or admin). Brings this instance's copy up to date with \
                   the domain's GitHub origin immediately, instead of waiting \
                   for the daemon's next poll: the same pull the poller runs, \
                   under the same per-domain lock. Refused on a read-only \
                   instance, and a conflict on a domain that has no origin to \
                   pull from or on an instance with no GitHub connection to \
                   pull through.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    responses(
        (
            status = 200,
            description = "The engine's own pull report for this one domain: \
                           whether it was already up to date, which files were \
                           applied or merged, which conflicts are waiting and \
                           which proposals changed state.",
            body = Object,
            example = json!({
                "domain": "eng",
                "up_to_date": false,
                "applied": ["notes/a.md"],
                "merged": [],
                "conflicts": [],
                "proposals": [],
                "skipped_large": [],
                "re_baselined": false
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
            description = "The caller is neither an instance admin nor a \
                           manager of this domain (the detail names the \
                           caller's access and says the server syncs the \
                           domain on its own schedule), the request did not \
                           echo its CSRF token, this instance is read-only, or \
                           the trusted-header identity names a disabled \
                           account.",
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
            description = "The domain has no team origin to pull from, GitHub \
                           is switched off on this instance, or it is on but \
                           no account is connected - the detail says which, \
                           and where to fix it. A repository that is simply \
                           missing is a different answer, carrying the \
                           remote's own not-found error.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn sync_now(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    // An instance admin, or a manager of the domain: see [`may_pull`]. A
    // domain the caller may not see is the 404 an unregistered name gets,
    // decided before the right, so the refusal says nothing about it.
    if identity.require_admin().is_err() {
        identity.require_account()?;
        require_domain_read(&state, &identity, &domain).await?;
        if let Some(right) = pull_right(&state, &identity, &domain).await? {
            crate::refuse_off_write_list(&state, &identity, &domain, Some(DomainRight::Manage))
                .await?;
            return Err(ApiError::forbidden(format!(
                "your access to this domain is {}, and only an instance admin or a manager \
                 of this domain may start a sync. The server syncs it on its own schedule.",
                super::member_level_word(right)
            )));
        }
    }
    refuse_read_only(&state)?;
    require_team_domain(&state, &domain, Refusal::Conflict)?;
    // The pull's own gate, not the status read's: see the doc comment.
    if !state.engine.github_ready().await {
        return Err(ApiError::conflict(
            "GitHub is not connected on this instance: connect it under \
             Administration > GitHub connection, then retry the sync",
        ));
    }
    let report = single_domain(
        state
            .engine
            .origin_update(Some(&domain), &identity.scope())
            .await?,
        &domain,
        "the pull",
    )?;
    Ok(Json(Value::Object(report)))
}

#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/reflection/restore/skip",
    tag = "reflection",
    operation_id = "skip_reflection_restore",
    summary = "End a waiting restore of a Reflection without restoring.",
    description = "Instance admins and managers of the domain (its manager \
                   or owner, and on a domain GitHub governs a GitHub \
                   maintainer or admin). A home instance whose Reflection \
                   folder is empty restores it from the backup branch \
                   `crystalline/reflections`, and the Reflection is \
                   `restoring` until that is done. When the backup can never \
                   be read (a repository this server may not read, a token \
                   that was taken back), this ends the wait: nothing is \
                   restored, the Reflection opens with its folder as it is, \
                   and the next backup removes from the head of the branch \
                   every file the folder does not hold (the branch history \
                   keeps them). The restore of a takeover from another \
                   server is stopped by an instance admin only: the old \
                   folder comes back, and the backup waits for a choice. The \
                   same as `crystalline reflect restore --skip <domain>`.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    responses(
        (
            status = 200,
            description = "The restore is ended.",
            body = Object,
            example = json!({ "domain": "eng", "skipped": true }),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller is neither an instance admin nor a \
                           manager of this domain, a manager asked to stop a \
                           takeover, the request did not echo \
                           its CSRF token, this instance is read-only, or the \
                           trusted-header identity names a disabled account.",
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
            description = "No restore of this domain's Reflection waits on \
                           this instance.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn skip_reflection_restore(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    // An instance admin, or a manager of the domain, as for a pull by hand.
    // A domain the caller may not see is the 404 an unregistered name gets,
    // decided first, so it says nothing about the domain.
    let instance_admin = identity.require_admin().is_ok();
    if !instance_admin {
        require_domain_read(&state, &identity, &domain).await?;
        identity.require_account()?;
        if let Some(right) = pull_right(&state, &identity, &domain).await? {
            return Err(ApiError::forbidden(format!(
                "your access to this domain is {}, and only an instance admin or a manager \
                 of this domain may end a restore of its Reflection.",
                super::member_level_word(right)
            )));
        }
    }
    refuse_read_only(&state)?;
    let skipped = state
        .engine
        .skip_reflection_restore(&domain, instance_admin)
        .await;
    match skipped {
        Ok(answer) => Ok(Json(answer)),
        Err(EngineError::Refused(text)) => Err(ApiError::conflict(text)),
        Err(e) => Err(e.into()),
    }
}

/// `GET /domains/{domain}/sync/changes` - what a share would do right now.
///
/// The preview PULLS first (freshness is part of previewing honestly), so it
/// writes the working tree and is refused on a read-only instance even though
/// it is a GET. It never writes to the origin.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/sync/changes",
    tag = "domains",
    operation_id = "get_domain_share_changes",
    summary = "Preview what sharing this team domain would do.",
    description = "Admin only, or an editor when this instance shares with personal \
                   GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App). Pulls the origin first, then reports the \
                   action a share would take (`create`, `update` with the \
                   proposal number and url, `stack` with the layer it would \
                   sit on, `amend` with the layer it would land on, \
                   `nothing_to_share`, `conflicts_pending`, \
                   `proposal_diverged`, `commit` with the branch a direct \
                   domain would commit onto, `proposal_open` with the number, \
                   url and title of the proposal that blocks a direct share, \
                   or, on a domain that reviews changes, of another member's \
                   open proposal, with `own: false` and `guidance`), \
                   the effective title and the changed \
                   files. The plan also carries `sharing` (`proposal` or \
                   `direct`, the domain's MANIFEST policy) and `repo`, so a \
                   client knows what kind of domain it is looking at before \
                   the action is read. On a direct domain the plan may \
                   also carry `note`, one or two sentences to show as given \
                   that say how the share will go: it opens a proposal if \
                   the branch refuses it again, or it opens a proposal \
                   because your proposal is still open. When the share \
                   would add the team marker (`team: github`) to the \
                   MANIFEST, the plan carries `team_marker`, `{ path, \
                   reason }`, beside the change list. A generated folder listing (`index.md`) is a change \
                   like any other here, because a share really carries it, but \
                   it is derived rather than written and is left out of the \
                   domain's `local_changes` count: a renderer counts these \
                   into one line rather than listing them beside the engrams. \
                   Each entry also carries `last_author`, the actor the \
                   file's own frontmatter records as having written it \
                   (`human:ada` for a person, an agent's own name for an \
                   agent) and null wherever there is nothing to read - a \
                   deleted file, one edited outside the engine. It is \
                   last-writer provenance rather than authorship, and it is \
                   what lets a client offer somebody their own changes first. \
                   Writes nothing to the origin; refused on a \
                   read-only instance because the freshness pull writes the \
                   working tree. Where this instance shares with personal \
                   GitHub identities, a caller who has connected none of \
                   their own still gets the plan - reading it needs nobody's \
                   personal credential - while `POST \
                   /domains/{domain}/sync/share` refuses until they connect.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    responses(
        (
            status = 200,
            description = "The share plan: the action it would take, the \
                           title it would carry and one entry per changed \
                           file. Each action carries its own fields - \
                           `number` and `url` for an `update`, `top_number` \
                           and `top_title` for a `stack` (the open layer the \
                           new one would sit on), `number`, `url`, `title` \
                           and `layers_above` for an `amend` (the layer it \
                           lands on and how many layers the amend would \
                           rebuild), `count` for \
                           `conflicts_pending`, and nothing extra for a \
                           `create` or a `nothing_to_share`. On a domain \
                           that reviews changes, a preview naming `files` \
                           answers `conflicts_pending` with `count` and \
                           `conflicts` (each `{ id, path, kind, moved_from, \
                           file, other, draft: true }`) when one of the \
                           caller's own drafts among them does not fit the \
                           team's text, and `changes` stays filled. A preview \
                           with no `files` keeps its action and names those \
                           drafts in `draft_conflicts`, in the same shape.",
            body = Object,
            examples(
                ("update" = (
                    summary = "The one open proposal would be updated in place.",
                    value = json!({
                        "action": "update",
                        "number": 4,
                        "url": "https://github.com/acme/knowledge/pull/4",
                        "effective_title": "Refine 2 engrams in kb",
                        "changes": [{
                            "path": "notes/a.md",
                            "kind": "modified",
                            "last_author": "human:ada"
                        }]
                    })
                )),
                ("stack" = (
                    summary = "A new layer would be stacked on the open one.",
                    value = json!({
                        "action": "stack",
                        "top_number": 4,
                        "top_title": "Refine 2 engrams in kb",
                        "effective_title": "Share 1 new engram in kb",
                        "changes": [{
                            "path": "notes/b.md",
                            "kind": "added",
                            "last_author": null
                        }]
                    })
                )),
                ("commit" = (
                    summary = "A direct domain would commit onto its branch.",
                    value = json!({
                        "action": "commit",
                        "branch": "main",
                        "sharing": "direct",
                        "repo": "acme/knowledge",
                        "effective_title": "Refine 2 engrams in kb",
                        "changes": [{
                            "path": "notes/a.md",
                            "kind": "modified",
                            "sha": "9f2c",
                            "last_author": "human:ada"
                        }]
                    })
                )),
            ),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), this \
                           instance is read-only, or the trusted-header \
                           identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or a domain with no team origin.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "GitHub is switched off on this instance, or it is \
                           on but no account is connected - the detail says \
                           which, and where to fix it.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn share_changes_preview(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_share_role_on(&state, &identity, &domain).await?;
    refuse_archived_share(&state, &identity, &domain).await?;
    refuse_read_only(&state)?;
    // The domain gate `sync_status` explains: a domain the caller may not see
    // is refused as one nobody registered.
    require_domain_read(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Missing)?;
    if !state.engine.github_ready().await {
        return Err(ApiError::conflict(
            "GitHub is not connected on this instance: connect it under \
             Administration > GitHub connection, then retry",
        ));
    }
    Ok(Json(
        state
            .engine
            .origin_share_preview(
                &domain,
                None,
                None,
                // A preview is always of the whole delta: what a browser
                // ticks boxes in is this list, so narrowing it here would
                // hide the very files somebody is choosing between.
                None,
                ShareActor::Account(caller.name().to_string()),
                // The plan is read-scope on this surface (spec section 6): an
                // editor who has connected no GitHub identity of their own
                // still sees what a share would carry, and finds the connect
                // where the Share button would have been. The share itself,
                // one route down, still refuses.
                PreviewCredential::ReadScopeFallback,
            )
            .await?,
    ))
}

/// What `POST /domains/{domain}/sync/share` takes: every field optional, since
/// the engine writes a summary of its own when no title is given and picks the
/// share's own target when no proposal is named.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "The proposal's title and description, optionally the \
                        open proposal to amend instead of stacking a new \
                        layer, and optionally the files to carry. All \
                        optional: with none of them, the share carries every \
                        unshared change under a title the engine generates \
                        from the changes themselves, and targets the layer it \
                        picks itself.")]
pub struct ShareBody {
    /// The pull request title. Defaults to a generated summary.
    #[serde(default)]
    #[schema(example = "Refine 2 engrams in kb")]
    pub title: Option<String>,
    /// A longer description of what changed and why.
    #[serde(default)]
    #[schema(example = "Sharper wording on the routing rules.")]
    pub description: Option<String>,
    /// An open proposal to amend, rather than letting the share pick its own
    /// target. Absent is the ordinary share: a new layer on the chain, or an
    /// update of the one living proposal off the stacked path.
    #[serde(default)]
    #[schema(example = 4)]
    pub proposal: Option<u64>,
    /// Share only these changed files, as domain-relative paths. Absent
    /// shares every unshared change; where the domain shares its generated
    /// listings, the `index.md` of each chosen file's folder rides along, and
    /// a path that is not among this domain's unshared changes is refused by
    /// name.
    #[serde(default)]
    #[schema(example = json!(["notes/a.md"]))]
    pub files: Option<Vec<String>>,
    /// On a domain that shares directly: `true` opens a proposal for this
    /// share, `false` tries the direct commit only and never falls back.
    /// Absent lets the engine decide from the refusal it recorded.
    #[serde(default)]
    #[schema(example = true)]
    pub as_proposal: Option<bool>,
}

/// `POST /domains/{domain}/sync/share` - propose this domain's local changes
/// to the team as a pull request.
///
/// A write against the origin, so a read-only instance refuses it, and it
/// needs a GitHub connection for the same reason the pull does: with no
/// credential it has nothing to publish with.
///
/// `proposal` in the body is the amend verb: it names the open layer to land
/// on instead of letting the share pick its own target. A number that is not
/// an open layer is a teaching refusal (422) naming what IS open, rather than
/// a silent share against the wrong target.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/sync/share",
    tag = "domains",
    operation_id = "share_domain",
    summary = "Share a team domain's local changes as a proposal.",
    description = "Admin only, or an editor when this instance shares with personal \
                   GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App). Opens a pull request against the domain's \
                   origin, stacks a new layer on the chain already open, or \
                   updates the one living proposal in place. With `proposal` \
                   in the body it amends that open layer instead, rebuilding \
                   the layers above it. Answers `nothing_to_share` when the \
                   team already has everything, `conflicts_pending` with the \
                   conflicts that need resolving first, and \
                   `proposal_diverged` when a reviewer moved the proposal \
                   branch and nothing was written. On a domain whose MANIFEST \
                   declares `sharing: direct` the share commits the selected \
                   files straight onto the connected branch instead and \
                   answers `committed` with the commit's sha and url; it \
                   answers `proposal_open` while any proposal is still open, \
                   `branch_protected` when the branch's rules refuse a direct \
                   commit and `branch_moved` when the branch moved twice \
                   while the share was prepared, each with guidance. \
                   `as_proposal: true` opens a proposal on a direct domain \
                   instead. A `branch_protected` answer carries `fallback: \
                   \"proposal\"` unless only another login's proposal is \
                   open, which no share may go into; after one, a refused \
                   share opens the \
                   proposal itself and answers `proposed` with `fell_back: \
                   true` and a `note`, and a commit that lands again carries \
                   a `note` too. The refusal is kept per GitHub login the \
                   share goes out on. While that login has a proposal \
                   open, a share with `proposal` naming it amends it, and \
                   one with `as_proposal: true` or after a refusal stacks \
                   on it or amends it. A `proposal` that names no open \
                   proposal of that login on a direct domain is a 422. \
                   A share that added the team marker (`team: github`) to \
                   the MANIFEST carries `team_marker`, `{ path, reason }`, \
                   and its pull request body or commit message says why. \
                   Refused on a read-only instance.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    request_body = ShareBody,
    responses(
        (
            status = 200,
            description = "The engine's own share outcome: `proposed` with the \
                           new proposal's number and url, `updated` carrying \
                           the proposal it refreshed, `nothing_to_share`, \
                           `conflicts_pending` with the conflicts (on a \
                           domain that reviews changes, the sharer's own \
                           drafts that do not fit the team's text, each \
                           with `draft: true`), or \
                           `proposal_diverged` with guidance. On a domain \
                           that reviews changes, while another member's \
                           proposal is open, on every forge, the answer is \
                           `proposal_open` with its number, url and title, \
                           `own: false` and `guidance`, a sentence to show \
                           as given that names whose proposal it is: share \
                           again once it is merged or closed. Nothing was \
                           written. An `updated` outcome on such a domain \
                           may carry `note`, a sentence to show in place of \
                           the headline, when the team merged the proposal \
                           while the update was on its way: a change the \
                           merge did not hold stays a draft.\n\nA domain \
                           that shares directly answers one of four outcomes \
                           instead: `committed` with the commit's sha, url \
                           and branch beside the three file lists (on a \
                           domain that reviews changes, with `free_error`, a \
                           sentence to show as given, when a draft the \
                           commit's deletion freed could not be updated), \
                           `proposal_open` with the number, url and title of \
                           another person's proposal that is still open; \
                           share again once it is merged or closed, \
                           `branch_protected` when the branch's own \
                           rules refuse a direct commit, and `branch_moved` \
                           when somebody else moved the branch while this \
                           share was prepared. Each of the three refusals \
                           carries guidance and nothing was written.\n\nA `proposed` \
                           or `updated` outcome also names where the proposal \
                           sits in its chain: `stack_number` is the chain's \
                           number on the forge and `stack_position` is \
                           `[layer, open layers]` with a 1-based layer. Both \
                           are null off the stacked path - an unstacked forge, \
                           a lone proposal - rather than absent, so one reader \
                           handles either path. On the stacked path \
                           `stack_position` is always set while `stack_number` \
                           is null when the call that groups the chain on the \
                           forge has not landed yet, so a client keys off \
                           `stack_position` to decide whether it is looking at \
                           a layer at all and names the stack number only when \
                           it has one.",
            body = Object,
            examples(
                ("proposed" = (
                    summary = "A reviewed domain opened a proposal.",
                    value = json!({
                        "outcome": "proposed",
                        "url": "https://github.com/acme/knowledge/pull/4",
                        "number": 4,
                        "branch": "crystalline/kb-20260821",
                        "added": ["notes/b.md"],
                        "updated": ["notes/a.md"],
                        "deleted": [],
                        "skipped_large": [],
                        "summary": "Refine 2 engrams in kb",
                        "stack_number": 42,
                        "stack_position": [2, 2]
                    })
                )),
                ("committed" = (
                    summary = "A direct domain committed onto its branch.",
                    value = json!({
                        "outcome": "committed",
                        "sha": "9f2c1a05e2",
                        "url": "https://github.com/acme/knowledge/commit/9f2c1a05e2",
                        "branch": "main",
                        "added": ["notes/b.md"],
                        "updated": ["notes/a.md"],
                        "deleted": [],
                        "skipped_large": [],
                        "summary": "Refine 2 engrams in kb"
                    })
                )),
            ),
        ),
        (
            status = 202,
            description = "The share is still running after 20 seconds. It \
                           goes on as a job on the server; `GET` on this \
                           path follows it. The body is the running job: \
                           `id`, `domain`, `actor`, `started`, `state: \
                           \"running\"`, `step`, `files_total`, \
                           `files_sent` and `request_id` (the id of this \
                           request). A share of this domain while one runs \
                           is refused with 409.",
            body = Object,
            example = json!({
                "id": "1765792800000-1",
                "domain": "kb",
                "actor": "ada",
                "started": "2026-12-15T10:00:00Z",
                "request_id": "3f2a9c41d0b7e85a",
                "state": "running",
                "files_total": 3000,
                "files_sent": 1200,
                "step": "uploading"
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
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), the \
                           request did not echo its CSRF token, this instance \
                           is read-only, or the trusted-header identity names \
                           a disabled account.",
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
            description = "The domain has no team origin to share with, \
                           GitHub is switched off on this instance, it is \
                           on but no account is connected, or a share of \
                           this domain is already running (the detail says \
                           who started it and when).",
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
            description = "The `proposal` named is not an open layer of this \
                           domain. The detail names the open layers with their \
                           positions in the chain, so a client can retry \
                           against a real number without a second call.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn share_now(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<ShareBody>,
) -> Result<Response, ApiError> {
    let caller = require_share_role_on(&state, &identity, &domain).await?;
    refuse_archived_share(&state, &identity, &domain).await?;
    refuse_read_only(&state)?;
    // The same gate one rung higher: this acts on the domain, so a caller who
    // may only read it is refused by level rather than served.
    require_domain_write(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Conflict)?;
    if !state.engine.github_ready().await {
        return Err(ApiError::conflict(
            "GitHub is not connected on this instance: connect it under \
             Administration > GitHub connection, then retry the share",
        ));
    }
    // The share runs as a job, so a proxy that closes this request or a
    // browser that goes away cannot stop it. A share that ends within the
    // wait answers as it always did; a longer one answers 202 with where it
    // stands, and `GET` on this path follows it.
    let run = state
        .engine
        .run_share(
            &domain,
            ShareRequest {
                title: body.title,
                description: body.description,
                proposal: body.proposal,
                files: body.files,
                as_proposal: body.as_proposal,
            },
            ShareActor::Account(caller.name().to_string()),
            Some(state.engine.share_wait()),
        )
        .await?;
    Ok(match run {
        ShareRun::Finished(answer) => Json(answer).into_response(),
        ShareRun::Running(job) => (StatusCode::ACCEPTED, Json(job.view())).into_response(),
    })
}

/// `GET /domains/{domain}/sync/share` - the last share of this domain this
/// server started: running, done with its result, or failed.
///
/// Read with the same gates as the share preview's read side: the share
/// role on this domain, the right to read it, and a team origin.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/sync/share",
    tag = "domains",
    operation_id = "share_domain_status",
    summary = "Read how the last share of a team domain went.",
    description = "Admin only, or an editor when this instance shares with personal \
                   GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App). A share runs \
                   as a job on the server, so it goes on when the request \
                   that started it closes. This answers the last share of \
                   the domain this server started, kept until the next one \
                   starts. A restart forgets it.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    responses(
        (
            status = 200,
            description = "The job. `state` is `running` with `step` \
                           (`preparing`, `uploading`, `committing` or \
                           `recording`), `files_total` (the added and \
                           modified files it sends) and `files_sent` (how \
                           many reached GitHub); `done` with `result`, the \
                           body the share answers when it ends within the \
                           wait of `POST`; or `failed` with `message`, \
                           `step`, `files_sent` and `files_total`. `actor` \
                           names who started it, `started` when and \
                           `request_id` the request that started it (the id \
                           its log lines carry, to report a failure with).",
            body = Object,
            examples(
                ("running" = (
                    summary = "A share is sending its files.",
                    value = json!({
                        "id": "1765792800000-1",
                        "domain": "kb",
                        "actor": "ada",
                        "started": "2026-12-15T10:00:00Z",
                        "request_id": "3f2a9c41d0b7e85a",
                        "state": "running",
                        "files_total": 3000,
                        "files_sent": 1200,
                        "step": "uploading"
                    })
                )),
                ("done" = (
                    summary = "A share committed onto its branch.",
                    value = json!({
                        "id": "1765792800000-1",
                        "domain": "kb",
                        "actor": "ada",
                        "started": "2026-12-15T10:00:00Z",
                        "request_id": "3f2a9c41d0b7e85a",
                        "state": "done",
                        "result": {
                            "outcome": "committed",
                            "sha": "9f2c1a05e2",
                            "url": "https://github.com/acme/knowledge/commit/9f2c1a05e2",
                            "branch": "main",
                            "added": ["notes/b.md"],
                            "updated": [],
                            "deleted": [],
                            "skipped_large": [],
                            "summary": "Share 1 new engram in kb"
                        }
                    })
                )),
                ("failed" = (
                    summary = "A share failed while it made its commit.",
                    value = json!({
                        "id": "1765792800000-1",
                        "domain": "kb",
                        "actor": "ada",
                        "started": "2026-12-15T10:00:00Z",
                        "request_id": "3f2a9c41d0b7e85a",
                        "state": "failed",
                        "message": "GitHub returned an unexpected answer (status 502): Bad Gateway",
                        "step": "committing",
                        "files_sent": 3000,
                        "files_total": 3000
                    })
                )),
            ),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), or the \
                           trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, a domain with no team origin, or \
                           no share of this domain ran since this server \
                           started.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn share_status(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    require_share_role_on(&state, &identity, &domain).await?;
    require_domain_read(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Missing)?;
    match state.engine.share_job(&domain) {
        Some(job) => Ok(Json(job.view())),
        None => Err(ApiError::not_found(format!(
            "No share of '{domain}' ran since this server started."
        ))),
    }
}

/// What `POST /domains/{domain}/sync/proposals/{number}/withdraw` takes.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "Whether withdrawing also puts the shared files back \
                        the way the team has them. Absent means false: the \
                        proposal closes and the working tree is left alone.")]
pub struct WithdrawBody {
    /// Restore the shared files from the origin as the proposal closes.
    #[serde(default)]
    #[schema(example = false)]
    pub revert: Option<bool>,
}

/// `POST /domains/{domain}/sync/proposals/{number}/withdraw` - close a
/// proposal on the forge, optionally putting the shared files back.
///
/// A write on both sides (the forge, and the working tree when `revert` is
/// asked for), so a read-only instance refuses it and a missing GitHub
/// connection is a 409 exactly as it is for the share.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/sync/proposals/{number}/withdraw",
    tag = "domains",
    operation_id = "withdraw_domain_proposal",
    summary = "Withdraw one of a team domain's open proposals.",
    description = "Admin only, or an editor when this instance shares with personal \
                   GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App). Closes the proposal's pull request, retires \
                   its branch and records it as withdrawn. The branch is \
                   deleted unless an open pull request is based on it or \
                   comes from it; then it is kept and the sync status \
                   names it under `kept_branches`. With \
                   `revert` true the shared files are restored from the \
                   origin as well, and files a reviewer amended on the \
                   proposal branch are left alone and reported under \
                   `skipped_diverged`. Refused on a read-only instance.",
    params(
        ("domain" = String, Path, description = "The registered team domain."),
        ("number" = u64, Path, description = "The proposal number to withdraw."),
    ),
    request_body = WithdrawBody,
    responses(
        (
            status = 200,
            description = "The engine's own withdraw report: the number, \
                           whether a live pull request was closed, the \
                           `withdrawn` status the record now carries and the \
                           working-tree lists a revert produced. \
                           `skipped_diverged` holds the paths whose local file \
                           moved on, `skipped_reverts` the paths whose \
                           pre-share content is nowhere to be had, \
                           `skipped_reflection` the paths in the domain's \
                           Reflection folder, which a revert never writes \
                           into once the Reflection is in effect - three \
                           different reasons a revert left a file alone. \
                           `repaired` says the chain around the withdrawn \
                           layer was rebuilt, and `restacked` names the NEW \
                           stack number that rebuild allocated: null covers \
                           both `no repair happened` and `the survivors no \
                           longer make a chain`, so a client reads it together \
                           with `repaired` rather than alone.",
            body = Object,
            example = json!({
                "number": 4,
                "closed": true,
                "status": "withdrawn",
                "restored": ["notes/a.md"],
                "deleted": [],
                "skipped_diverged": [],
                "skipped_reverts": [],
                "skipped_reflection": [],
                "repaired": true,
                "restacked": 43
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
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), the \
                           request did not echo its CSRF token, this instance \
                           is read-only, or the trusted-header identity names \
                           a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or no such proposal.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The domain has no team origin, GitHub is switched \
                           off on this instance, or it is on but no account \
                           is connected.",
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
pub async fn withdraw_proposal(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, number)): ApiPath<(String, u64)>,
    ApiJson(body): ApiJson<WithdrawBody>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_share_role_on(&state, &identity, &domain).await?;
    refuse_archived_share(&state, &identity, &domain).await?;
    refuse_read_only(&state)?;
    // The same gate one rung higher: this acts on the domain, so a caller who
    // may only read it is refused by level rather than served.
    require_domain_write(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Conflict)?;
    if !state.engine.github_ready().await {
        return Err(ApiError::conflict(
            "GitHub is not connected on this instance: connect it under \
             Administration > GitHub connection, then retry the withdraw",
        ));
    }
    Ok(Json(
        state
            .engine
            .origin_withdraw(
                &domain,
                Some(number),
                body.revert.unwrap_or(false),
                ShareActor::Account(caller.name().to_string()),
            )
            .await?,
    ))
}

/// `GET /domains/{domain}/sync/conflicts/{id}` - one recorded conflict in
/// full, both sides included, so a client can render a merge view.
///
/// An OFFLINE verb: everything it reads is on this machine already, so unlike
/// the share routes beside it there is no connection check. A pure read, so a
/// read-only instance serves it.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/sync/conflicts/{id}",
    tag = "domains",
    operation_id = "get_domain_conflict",
    summary = "One recorded conflict, with every side.",
    description = "Admin only, or an editor when this instance shares with personal \
                   GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App). Reads the conflict the domain's origin state \
                   recorded under this id: the base and upstream sides kept \
                   beside it, plus the current local content. A side that \
                   exists but is not UTF-8 comes back null with `note` saying \
                   so. Entirely local - no GitHub connection is needed, and a \
                   read-only instance serves it.",
    params(
        ("domain" = String, Path, description = "The registered team domain."),
        ("id" = String, Path, description = "The conflict id from the sync status."),
    ),
    responses(
        (
            status = 200,
            description = "The conflict and its three sides.",
            body = Object,
            example = json!({
                "id": "a1b2c3d4",
                "path": "notes/a.md",
                "kind": "both_modified",
                "detected_at": "2026-08-10T08:00:00Z",
                "base": "---\ntitle: A\n---\n\nthe shared start\n",
                "local": "---\ntitle: A\n---\n\nmy version\n",
                "upstream": "---\ntitle: A\n---\n\nthe team's version\n",
                "note": null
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
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), or the \
                           trusted-header identity names a disabled \
                           account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, a domain with no team origin, or no \
                           open conflict with that id.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "GitHub is switched off on this instance.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn conflict_detail(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, id)): ApiPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    // The same gate the resolve carries, for the same reason: whoever may
    // settle a conflict has to be able to read the three sides they are
    // choosing between first.
    require_share_role_on(&state, &identity, &domain).await?;
    // No connection check: every side of a conflict is already on this
    // machine. See the doc comment.
    // The domain gate `sync_status` explains: a domain the caller may not see
    // is refused as one nobody registered.
    require_domain_read(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Missing)?;
    Ok(Json(
        state
            .engine
            .origin_conflict_detail(&domain, Some(&id), None)
            .await?,
    ))
}

/// What `POST /domains/{domain}/sync/conflicts/{id}/resolve` takes.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "How to settle the conflict: keep `mine`, take \
                        `theirs`, or write `merged` content of your own. \
                        `content` belongs to `merged` and to nothing else.")]
pub struct ResolveBody {
    /// mine | theirs | merged
    #[schema(example = "theirs")]
    pub resolution: String,
    /// The merged markdown. Required for `merged`, meaningless otherwise.
    #[serde(default)]
    #[schema(example = "---\ntitle: A\n---\n\nboth points, one file\n")]
    pub content: Option<String>,
    /// For a draft conflict: the `upstream_sha256` its sides answered when
    /// they were shown. When the team's side changed since, the resolve is
    /// refused with 409 and nothing changes, so nobody settles against team
    /// text they did not see. Left out, nothing is checked. The folder's
    /// conflict route ignores it.
    #[serde(default)]
    #[schema(example = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
    pub expected_upstream_sha256: Option<String>,
}

/// `POST /domains/{domain}/sync/conflicts/{id}/resolve` - settle one recorded
/// conflict, addressed by its id.
///
/// Offline like the detail read beside it, so no connection check; a write to
/// the working tree, so a read-only instance refuses it.
///
/// The engine's own resolve verb takes a PATH, because that is what an agent
/// naming a conflict at the CLI has. A browser has the id the status listed,
/// which is the stabler handle: this route looks the path up through
/// [`crate::engine::Engine::origin_conflict_detail`] first, so a resolve can
/// never land on some other conflict that happens to share a path. It settles
/// the folder's conflict only, through
/// [`crate::engine::Engine::origin_resolve_folder`]: a draft of the caller's
/// at that path is settled on [`resolve_draft_conflict`], by its own id.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/sync/conflicts/{id}/resolve",
    tag = "domains",
    operation_id = "resolve_domain_conflict",
    summary = "Resolve one recorded conflict by id.",
    description = "Admin only, or an editor when this instance shares with personal \
                   GitHub identities (`github.share_identity` = \
                   `personal`, the default with a GitHub App). Settles the conflict by keeping the local \
                   side (`mine`), taking the team's (`theirs`) or writing \
                   merged content (`merged`, which requires `content`), then \
                   re-indexes the domain. A file under `assets/` never \
                   merges: taking the team's file first keeps a copy of the \
                   folder's, and the receipt says so (`file`, `kept_copy`, \
                   `kept_note`). This settles only a conflict the pull \
                   recorded in the folder. A draft's conflict is settled \
                   through `resolve_draft_conflict`. Entirely local - no GitHub \
                   connection is needed - but it writes, so a read-only \
                   instance refuses it.",
    params(
        ("domain" = String, Path, description = "The registered team domain."),
        ("id" = String, Path, description = "The conflict id from the sync status."),
    ),
    request_body = ResolveBody,
    responses(
        (
            status = 200,
            description = "The path that was resolved and how many conflicts \
                           this domain still has open.",
            body = Object,
            example = json!({ "resolved": "notes/a.md", "remaining": 0 }),
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not share on this instance (an \
                           admin, or an editor when \
                           `github.share_identity` is `personal`, the default with a GitHub App; on a domain \
                           GitHub governs, whoever may write it), the \
                           request did not echo its CSRF token, this instance \
                           is read-only, or the trusted-header identity names \
                           a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, a domain with no team origin, or no \
                           open conflict with that id.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The domain has no team origin, or GitHub is \
                           switched off on this instance.",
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
            description = "An unknown `resolution`, `merged` with no \
                           `content` to write, or `merged` for a file under \
                           `assets/`, which never merges.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn resolve_conflict(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, id)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<ResolveBody>,
) -> Result<Json<Value>, ApiError> {
    let caller = require_share_role_on(&state, &identity, &domain).await?;
    // Taking GitHub's side is what a pull does, and a pull still applies on
    // an archived domain: it leaves nothing unshared, so only "mine" and
    // "merged" are refused there, as the engine path does.
    if body.resolution != "theirs" {
        refuse_archived_share(&state, &identity, &domain).await?;
    }
    refuse_read_only(&state)?;
    // The same gate one rung higher: this acts on the domain, so a caller who
    // may only read it is refused by level rather than served.
    require_domain_write(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Conflict)?;
    // Resolve BY ID: look the path up first, then run the path-based verb.
    let detail = state
        .engine
        .origin_conflict_detail(&domain, Some(&id), None)
        .await?;
    let path = detail["path"]
        .as_str()
        .ok_or_else(|| ApiError::not_found(format!("no open conflict {id}")))?
        .to_string();
    let (keep, content) = resolution_of(&body)?;
    // The folder's conflict and nothing else: a draft of the caller's at the
    // same path is settled on the draft routes, by its own id.
    Ok(Json(
        state
            .engine
            .origin_resolve_folder(
                &domain,
                &path,
                keep,
                content.as_deref(),
                ShareActor::Account(caller.name().to_string()),
            )
            .await?,
    ))
}

/// What a resolve whose write failed answers: a server fault, in words that
/// name no place on this server's disk and say that nothing changed.
const NOT_SETTLED: &str = "The conflict could not be settled, so nothing was \
     changed. Try again, or ask whoever runs this server to look at its log.";

/// Which half of a draft conflict route failed, for [`draft_conflict_error`].
#[derive(Clone, Copy)]
enum Step {
    /// Reading the caller's conflicts: the list, the sides.
    Read,
    /// Settling one: the resolve. A read that fails there comes back from the
    /// engine already as the read sentence, a refusal and not a fault.
    Write,
}

/// An engine error on a draft conflict route, as the caller is told it. A
/// failure on the server's side (anything REST would answer 500: a read or
/// write that failed, a team state file that cannot be parsed) is logged with
/// its cause and answered in a sentence that names no place on this server's
/// disk: on a read, 422 with the sentence the list and the status give; on a
/// write, 500 with [`NOT_SETTLED`]. Every other refusal is answered as the
/// engine words it.
fn draft_conflict_error(domain: &str, step: Step, e: EngineError) -> ApiError {
    let cause = e.to_string();
    let api: ApiError = e.into();
    if api.status != StatusCode::INTERNAL_SERVER_ERROR {
        return api;
    }
    tracing::warn!(domain, "a draft conflict route failed: {cause}");
    match step {
        Step::Read => ApiError::unprocessable(crate::engine::CONFLICTS_UNREADABLE),
        Step::Write => ApiError::internal(NOT_SETTLED),
    }
}

/// `GET /domains/{domain}/drafts/conflicts` - the caller's own draft conflicts.
///
/// Any account that may read the domain: a draft is its author's, so nobody
/// needs the share role to see their own. Never pulls, so it is served on a
/// read-only instance and with no connection. A domain whose drafts do not
/// stay open lists nothing here, whatever rows are left.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/drafts/conflicts",
    tag = "domains",
    operation_id = "list_draft_conflicts",
    summary = "List your own draft conflicts in a domain that reviews changes.",
    description = "Any signed-in account that may read the domain. Lists \
                   the caller's own drafts that do not fit the team's text, \
                   and the drafts an update merged team changes into. Never \
                   anybody else's. A domain that does not review changes \
                   lists nothing. Entirely local, so a read-only instance \
                   serves it.",
    params(("domain" = String, Path, description = "The registered domain.")),
    responses(
        (
            status = 200,
            description = "Your conflicts and merged drafts.",
            body = super::schemas::DraftConflictsResponse,
            example = json!({
                "conflicts": [{
                    "id": "d3f9a1c2",
                    "path": "notes/plan.md",
                    "kind": "EditEdit",
                    "draft": true,
                    "moved_from": null,
                    "file": false,
                    "other": null,
                    "page_kind": null
                }],
                "merged": []
            }),
        ),
        (
            status = 401,
            description = "No identity, or the anonymous viewer, which holds no draft.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, or one the caller may not see.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "Your conflicts cannot be read, so none are listed; \
                           the detail says why and what to do.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn list_draft_conflicts(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    require_domain_read(&state, &identity, &domain).await?;
    let user = identity.require_account()?;
    if !state.engine.drafts_stay_open(&domain) {
        return Ok(Json(
            serde_json::json!({ "conflicts": [], "merged": [], "settle_note": null }),
        ));
    }
    let mut answer = state
        .engine
        .own_draft_conflicts(&domain, user.name.as_str())
        .await
        .map_err(|e| draft_conflict_error(&domain, Step::Read, e))?;
    let held = answer["conflicts"]
        .as_array()
        .is_some_and(|conflicts| !conflicts.is_empty());
    let note = match held {
        true => settle_note(&state, &identity, &domain).await,
        false => None,
    };
    answer["settle_note"] = serde_json::json!(note);
    Ok(Json(answer))
}

/// What a person told about their draft conflicts may not do with them here,
/// in plain words, or `None` when every choice is open. The resolve route
/// refuses each of these; this says so before anybody presses.
async fn settle_note(state: &RestState, identity: &Identity, domain: &str) -> Option<String> {
    if refuse_read_only(state).is_err() {
        return Some(
            "This server is read-only, so these drafts cannot be settled here.".to_string(),
        );
    }
    if let Err(refused) = require_domain_write(state, identity, domain).await {
        return Some(not_writable_note(state.access.governs(domain), &refused));
    }
    // Taking the team's text is what a pull does, so it stays open on a
    // locked domain and on an archived repository; the other two do not.
    if state.engine.domain_is_read_only(domain).await {
        return Some(
            "This domain is read-only. Until its owner or a manager turns read-only off, you can only take \
             the team's text for these drafts."
                .to_string(),
        );
    }
    if state.engine.github_archived_repo(domain).is_some() {
        return Some(
            "This domain's repository is archived, so you can only take the team's text for \
             these drafts."
                .to_string(),
        );
    }
    None
}

/// The note for a person the write gate refuses. On a domain GitHub governs,
/// the gate's own sentence is the way out (link GitHub, or why the link
/// cannot help yet), and the domain's owner cannot grant what GitHub decides.
/// Anywhere else write access is the owner's to give.
fn not_writable_note(governed: bool, refused: &ApiError) -> String {
    // Anything but a refusal (an access layer that could not be read) is a
    // fault of the server's: its detail holds a cause chain, which is for the
    // log, not for the person.
    if refused.status != axum::http::StatusCode::FORBIDDEN {
        return "These drafts cannot be settled here right now. Try again later.".to_string();
    }
    if governed {
        let mut said = refused.detail.chars();
        let sentence = match said.next() {
            Some(first) => first.to_uppercase().chain(said).collect::<String>(),
            None => String::new(),
        };
        return format!("These drafts cannot be settled here yet. {sentence}");
    }
    "You cannot write in this domain, so these drafts cannot be settled here. Ask its owner for \
     write access."
        .to_string()
}

/// `GET /domains/{domain}/drafts/conflicts/{id}` - one of the caller's own
/// draft conflicts with its three sides.
///
/// Gated as the list beside it. An id that is not the caller's is not found,
/// in the words an id nobody holds is, so it says nothing about somebody
/// else's draft.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/drafts/conflicts/{id}",
    tag = "domains",
    operation_id = "get_draft_conflict",
    summary = "One of your draft conflicts, with every side.",
    description = "Any signed-in account that may read the domain, for its \
                   own conflict only. `base` is the text the draft started \
                   from, `local` the draft and `upstream` the team's text. \
                   A side with no text is null and `note` says why. \
                   Entirely local, so a read-only instance serves it.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        ("id" = String, Path, description = "The conflict id from the list."),
    ),
    responses(
        (
            status = 200,
            description = "The conflict and its sides.",
            body = super::schemas::DraftConflictSides,
            example = json!({
                "id": "d3f9a1c2",
                "path": "notes/plan.md",
                "kind": "EditEdit",
                "draft": true,
                "detected_at": null,
                "base": "---\ntitle: Plan\n---\n\nthe shared start\n",
                "local": "---\ntitle: Plan\n---\n\nmy version\n",
                "upstream": "---\ntitle: Plan\n---\n\nthe team's version\n",
                "moved_from": null,
                "other": null,
                "page_kind": null,
                "page_upstream": null,
                "old_draft": false,
                "moved_to": null,
                "note": null
            }),
        ),
        (
            status = 401,
            description = "No identity, or the anonymous viewer.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, one the caller may not see, a \
                           domain that does not review changes, or no \
                           conflict with that id among the caller's drafts.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "Your conflicts cannot be read; the detail says why \
                           and what to do.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn get_draft_conflict(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, id)): ApiPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require_domain_read(&state, &identity, &domain).await?;
    let user = identity.require_account()?;
    if !state.engine.drafts_stay_open(&domain) {
        return Err(crate::engine::not_among_drafts(&domain, &id).into());
    }
    Ok(Json(
        state
            .engine
            .draft_conflict_sides(&domain, user.name.as_str(), &id)
            .await
            .map_err(|e| draft_conflict_error(&domain, Step::Read, e))?,
    ))
}

/// `POST /domains/{domain}/drafts/conflicts/{id}/resolve` - settle one of the
/// caller's own draft conflicts.
///
/// Gated as every write: the domain write right, a refusal on a read-only
/// instance, the CSRF token the router asks of every write, and on an
/// archived repository a refusal for anything but taking the team's text.
/// The share role is not asked: settling a draft writes only the author's
/// draft. The id is looked up among the caller's own conflicts by the engine
/// under the origin lock, so somebody else's id, or the folder's, is not
/// found.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/drafts/conflicts/{id}/resolve",
    tag = "domains",
    operation_id = "resolve_draft_conflict",
    summary = "Settle one of your draft conflicts.",
    description = "Any account that may write the domain, for its own \
                   conflict only. Keep your draft (`mine`), take the team's \
                   text and end the draft (`theirs`), or write `merged` \
                   content into the draft. A file is never merged. Entirely \
                   local, but it writes, so a read-only instance refuses it.",
    params(
        ("domain" = String, Path, description = "The registered domain."),
        ("id" = String, Path, description = "The conflict id from the list."),
    ),
    request_body = ResolveBody,
    responses(
        (
            status = 200,
            description = "Where the resolution landed and how many of your \
                           conflicts are left.",
            body = super::schemas::DraftResolveReceipt,
            example = json!({
                "resolved": "notes/plan.md",
                "remaining": 0,
                "draft": true,
                "kept": "mine",
                "deletion": false,
                "kept_copy": false
            }),
        ),
        (
            status = 401,
            description = "No identity, or the anonymous viewer.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not write this domain, the request \
                           did not echo its CSRF token, this instance is \
                           read-only, the domain's repository is archived \
                           or its MANIFEST says `read_only: on` (both except \
                           for `theirs`), the result would switch \
                           `read_only` on (the owner's step), or the \
                           trusted-header identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 404,
            description = "No such domain, one the caller may not see, a \
                           domain that does not review changes, or no \
                           conflict with that id among the caller's drafts.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "The team's side changed since the sides named \
                           in `expected_upstream_sha256` were read, so \
                           nothing was settled: read the sides again. Or \
                           another instance on this shared database hosts \
                           this file domain, so it is written there.",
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
            description = "An unknown `resolution`, `merged` with no \
                           `content`, a merge of a file, a resolution the \
                           draft refuses, or your conflicts cannot be read, \
                           which blocks every resolve until they can; the \
                           detail says why and what to do.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "The conflict could not be settled for a reason on \
                           the server's side, so nothing was changed. The \
                           detail says so and names no place on the server's \
                           disk; the cause is in the server's log.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn resolve_draft_conflict(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, id)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<ResolveBody>,
) -> Result<Json<Value>, ApiError> {
    require_domain_write(&state, &identity, &domain).await?;
    let user = identity.require_account()?;
    refuse_read_only(&state)?;
    // Taking the team's text is what a pull does, and a pull still applies on
    // an archived domain, as on the share surface.
    if body.resolution != "theirs" {
        refuse_archived_share(&state, &identity, &domain).await?;
    }
    let (keep, content) = resolution_of(&body)?;
    let receipt = state
        .engine
        .resolve_own_draft_conflict(
            &domain,
            &id,
            keep,
            content.as_deref(),
            body.expected_upstream_sha256.as_deref(),
            ShareActor::Account(user.name.clone()),
        )
        .await
        .map_err(|e| draft_conflict_error(&domain, Step::Write, e))?;
    Ok(Json(warning_for_the_reader(&domain, receipt)))
}

/// What a person reads when her settled draft landed but this server could
/// not keep its copy on disk. The engine's own sentence names a command and a
/// folder of the server's, which only whoever runs it can act on; it goes to
/// the log, and she reads what is true for her.
const DRAFT_NOT_BACKED_UP: &str = "Your choice is saved, but this server could not keep a \
     backup copy of it. Ask whoever runs this server to look at its log.";

/// A resolve receipt with its `draft_warning` worded for the person reading
/// it, as [`DRAFT_NOT_BACKED_UP`] says why.
fn warning_for_the_reader(domain: &str, mut receipt: Value) -> Value {
    if let Some(warning) = receipt.get("draft_warning").and_then(Value::as_str) {
        tracing::warn!(domain, "a settled draft was not mirrored: {warning}");
        receipt["draft_warning"] = Value::String(DRAFT_NOT_BACKED_UP.to_string());
    }
    receipt
}

/// A [`ResolveBody`] as the engine's resolve verbs take it: `keep` for
/// `mine` or `theirs`, `content` for `merged`.
fn resolution_of(body: &ResolveBody) -> Result<(Option<&'static str>, Option<Vec<u8>>), ApiError> {
    match body.resolution.as_str() {
        "mine" => Ok((Some("mine"), None)),
        "theirs" => Ok((Some("theirs"), None)),
        "merged" => match &body.content {
            Some(text) => Ok((None, Some(text.clone().into_bytes()))),
            None => Err(ApiError::unprocessable(
                "resolution merged requires content",
            )),
        },
        other => Err(ApiError::unprocessable(format!(
            "resolution must be mine, theirs or merged, got '{other}'"
        ))),
    }
}

/// `GET /domains/{domain}/changes` - every unshared change, offline.
///
/// The sibling of `/sync/changes` that never pulls: the working tree against
/// the base this machine already holds, or in review mode the caller's own
/// drafts against the folder. Served read-only and without a GitHub
/// connection for that reason, and gated on domain READ rather than the
/// share role: looking is not sharing.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/changes",
    tag = "domains",
    operation_id = "list_domain_changes",
    summary = "List a team domain's unshared changes, offline.",
    description = "Any caller who may read the domain. Compares the working \
                   tree with the base snapshot this machine holds - or, in a \
                   domain that reviews changes, the caller's own drafts with \
                   the folder - and names every file that differs with its \
                   kind (`added`, `modified`, `deleted`), the SHA-256 of its \
                   current content (`sha`, null for a deletion), both sizes, \
                   whether either side is binary, and the engram it holds. \
                   Generated folder listings never appear. Never pulls and \
                   never contacts GitHub, so it is served on a read-only \
                   instance and with no connection; `mode` says `team` or \
                   `review`, and an anonymous reader of a reviewing domain \
                   gets an empty list.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    responses(
        (
            status = 200,
            description = "The changes, sorted by path, and the files too large to share.",
            body = Object,
            example = json!({
                "domain": "kb",
                "mode": "team",
                "changes": [
                    { "path": "notes/a.md", "kind": "modified", "sha": "9f2c", "size_before": 1204, "size_after": 1388, "binary": false, "engram": { "permalink": "notes/a", "title": "A sharper rule" } },
                    { "path": "notes/old.md", "kind": "deleted", "sha": null, "size_before": 880, "size_after": null, "binary": false, "engram": { "permalink": "notes/old", "title": "Old" } }
                ],
                "skipped_large": []
            }),
        ),
        (status = 401, description = "No identity.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 404, description = "No such domain, none this caller may see, or one with no team origin.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 409, description = "GitHub is switched off on this instance.", body = ProblemDetail, content_type = "application/problem+json"),
    ),
)]
pub async fn list_domain_changes(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    require_domain_read(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Missing)?;
    Ok(Json(
        state
            .engine
            .local_changes(&domain, &change_actor(&identity))
            .await?,
    ))
}

/// `GET /domains/{domain}/changes/{*path}` - both sides of one change.
#[utoipa::path(
    get,
    path = "/api/v1/domains/{domain}/changes/{path}",
    tag = "domains",
    operation_id = "get_domain_change",
    summary = "Both sides of one unshared change.",
    description = "Any caller who may read the domain. The team's copy \
                   (`base`, null for an addition) and this machine's or the \
                   caller's draft (`current`, null for a deletion) as text, \
                   beside the row the list reports. A binary file carries \
                   null texts and its sizes; a text side above 1 MiB is \
                   withheld with `too_large` true. 404 for a path that is not \
                   among the domain's unshared changes.",
    params(
        ("domain" = String, Path, description = "The registered team domain."),
        ("path" = String, Path, description = "The domain-relative path, as the list reported it."),
    ),
    responses(
        (
            status = 200,
            description = "The change with both texts.",
            body = Object,
            example = json!({ "domain": "kb", "path": "notes/a.md", "kind": "modified", "sha": "9f2c", "binary": false, "size_before": 1204, "size_after": 1388, "base": "---\ntitle: A\n---\n\nthe old rule\n", "current": "---\ntitle: A\n---\n\nthe sharper rule\n", "too_large": false, "engram": { "permalink": "notes/a", "title": "A" } }),
        ),
        (status = 401, description = "No identity.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 404, description = "No such domain, or a path that is not among its unshared changes.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 409, description = "GitHub is switched off on this instance.", body = ProblemDetail, content_type = "application/problem+json"),
    ),
)]
pub async fn get_domain_change(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath((domain, path)): ApiPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require_domain_read(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Missing)?;
    Ok(Json(
        state
            .engine
            .local_change(
                &domain,
                &path,
                &change_actor(&identity),
                Some(crate::origin::MAX_DIFF_TEXT_BYTES),
            )
            .await?,
    ))
}

/// One path a discard names, with the digest the caller looked at.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
pub struct DiscardTargetBody {
    /// The domain-relative path, as the list reported it.
    #[schema(example = "notes/a.md")]
    pub path: String,
    /// The `sha` the list reported for it: the current content's digest for
    /// an addition or a modification, null for a deletion. A file that no
    /// longer hashes to it is refused as `changed_since`.
    #[serde(default)]
    #[schema(example = "9f2c")]
    pub sha: Option<String>,
}

/// What `POST /domains/{domain}/changes/discard` takes.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(
    description = "The paths to put back the way the team has them, each with the digest the caller looked at. Must name at least one."
)]
pub struct DiscardBody {
    pub paths: Vec<DiscardTargetBody>,
}

/// `POST /domains/{domain}/changes/discard` - put chosen paths back.
///
/// A write to the working tree (or a clear of the caller's drafts), so a
/// read-only instance refuses it and it needs domain WRITE; never a write to
/// the origin, so no connection is needed and no share role either.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/changes/discard",
    tag = "domains",
    operation_id = "discard_domain_changes",
    summary = "Discard chosen unshared changes.",
    description = "An editor or an admin with write access to the domain. \
                   Each named path is put back the way the team has it: a \
                   modification gets the team's copy back, an addition is \
                   deleted, a deletion is restored, and in a domain that \
                   reviews changes the caller's own draft of the path is \
                   cleared. A file an open proposal already carries goes \
                   back to the proposal's content, not the older team copy. \
                   The index is updated at once. Always 200 once the body \
                   parses: refusals are per path, under `refused` with a \
                   reason - `changed_since` (the file moved since the digest \
                   was read), `not_a_change`, `no_base_copy` (the content it \
                   goes back to is not at hand; `detail` says why: \
                   `no_blob_recorded`, `not_fetched`, `fetch_failed` or \
                   `digest_mismatch`), `share_pending` (the last share into \
                   the proposal that carries the file did not finish, so \
                   what it carries is not known here; `proposal` names it, \
                   and a share into it finishes it), `unknown_path`, \
                   `open_in_editor` (a draft somebody has open). Works offline; it reads a file \
                   from GitHub only to restore a proposal shared by an older \
                   version, and never writes there. Refused on a read-only \
                   instance.",
    params(("domain" = String, Path, description = "The registered team domain.")),
    request_body = DiscardBody,
    responses(
        (
            status = 200,
            description = "What happened to each path.",
            body = Object,
            example = json!({ "domain": "kb", "restored": ["notes/a.md"], "deleted": ["notes/new.md"], "cleared": [], "refused": [{ "path": "notes/b.md", "reason": "changed_since" }], "reindexed": 2 }),
        ),
        (status = 401, description = "No identity, or an anonymous one.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 403, description = "No write right on this domain (a viewer, a membership below editor, or on a domain GitHub governs no GitHub write), or a read-only instance.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 404, description = "No such domain, or none this caller may see.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 409, description = "Not a team domain, or GitHub is switched off on this instance.", body = ProblemDetail, content_type = "application/problem+json"),
        (status = 422, description = "An empty path list.", body = ProblemDetail, content_type = "application/problem+json"),
    ),
)]
pub async fn discard_domain_changes(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<DiscardBody>,
) -> Result<Json<Value>, ApiError> {
    refuse_read_only(&state)?;
    let caller = require_domain_write(&state, &identity, &domain).await?;
    require_team_domain(&state, &domain, Refusal::Conflict)?;
    if body.paths.is_empty() {
        return Err(ApiError::unprocessable(
            "paths must name at least one change to discard",
        ));
    }
    let targets: Vec<DiscardTarget> = body
        .paths
        .into_iter()
        .map(|t| DiscardTarget {
            path: t.path,
            sha256: t.sha,
        })
        .collect();
    Ok(Json(
        state
            .engine
            .discard_local_changes(
                &domain,
                &targets,
                &ShareActor::Account(caller.name().to_string()),
            )
            .await?,
    ))
}

/// Whose drafts a change read is about on this surface: the session's
/// account, or nobody for the anonymous viewer, who holds no draft anywhere
/// and is answered an empty list by the engine.
fn change_actor(identity: &Identity) -> ShareActor {
    match identity.scope() {
        crate::scope::Scope::User { account, .. } => ShareActor::Account(account),
        _ => ShareActor::HttpAgent,
    }
}

/// How a sync endpoint refuses a domain that is not a team domain: the status
/// resource does not exist there (GET), while the pull action exists on every
/// domain path and conflicts with the server's state (POST).
enum Refusal {
    Missing,
    Conflict,
}

/// The shared pre-check both sync endpoints open with: the domain exists (a
/// 404 straight out of the engine otherwise), it has an origin, and the
/// feature that reaches origins at all is on.
///
/// The GitHub check is here rather than left to the engine because both origin
/// verbs answer `RemoteError::NotEnabled`, which this surface classifies as a
/// bare 422: true, but useless to a card that would then have to explain a
/// state it cannot see. The order matters as much as the checks - a domain
/// with no origin is refused before the feature flag is consulted, so a local
/// domain reads as "no sync card" on every instance rather than flipping to a
/// GitHub complaint when someone turns the feature off.
///
/// What this does NOT check is whether an account is connected. The feature
/// flag is a property of the instance and reads the same to both verbs, while
/// a missing credential does not: the pull cannot proceed without one (see
/// [`sync_now`]) and the status read is expected to report the state instead
/// (see [`sync_status`]). Keeping the connection out of the shared helper is
/// what lets those two answers differ.
fn require_team_domain(state: &RestState, domain: &str, refusal: Refusal) -> Result<(), ApiError> {
    if !state.engine.domain_has_origin(domain)? {
        return Err(match refusal {
            Refusal::Missing => ApiError::not_found(format!(
                "domain '{domain}' has no team origin; only a GitHub team \
                 domain has sync status"
            )),
            Refusal::Conflict => ApiError::conflict(format!(
                "domain '{domain}' is not a team domain; syncing applies to \
                 GitHub team domains only"
            )),
        });
    }
    if !state.engine.github_enabled() {
        return Err(github_off_conflict());
    }
    Ok(())
}

/// The one sentence every sync surface refuses a GitHub-off instance with,
/// written once so the per-domain routes and the instance-wide summary teach
/// the same fix. A 409 rather than the 422 `RemoteError::NotEnabled` maps to:
/// the state is the instance's, not the request's, and the detail names the
/// screen that changes it.
fn github_off_conflict() -> ApiError {
    ApiError::conflict(
        "GitHub is switched off on this instance, so no origin can be \
         reached: turn it on under Administration > GitHub connection",
    )
}

/// The mode `PUT /domains/{domain}/review` puts a domain in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReviewModeArg {
    /// Every write joins its author's own draft; the folder the team shares
    /// changes only through a reviewed proposal.
    Overlay,
    /// Every write lands in the folder straight away, which is how a domain
    /// starts out.
    Direct,
}

/// What one actor's drafts become when the domain stops reviewing changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum FoldArg {
    /// Write them into the folder the team shares.
    Fold,
    /// End them. The folder never hears about them.
    Discard,
}

/// The body `PUT /domains/{domain}/review` takes.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "The mode this domain takes changes in, and - when \
                        leaving review mode - what happens to each actor's \
                        private drafts. Omit `folds` to ask for the plan \
                        instead of making the change; `overlay` never takes \
                        one, since a domain that has not been reviewing yet \
                        holds no drafts for anybody to decide about.")]
pub struct ReviewBody {
    /// `overlay` reviews changes before they land, `direct` takes them
    /// straight into the folder.
    #[schema(example = "overlay")]
    pub mode: ReviewModeArg,
    /// One choice per actor holding drafts, keyed by the actor's name. Absent -
    /// or an explicit `null`, which is what a client holding the field as
    /// nullable sends when it has no answers - asks for the plan and writes
    /// nothing; a map makes the change and has to name every actor the plan
    /// names, and nobody else.
    #[serde(default)]
    pub folds: Option<std::collections::BTreeMap<String, FoldArg>>,
}

/// `PUT /domains/{domain}/review` - whether this domain reviews changes before
/// they land, and what happens to the drafts on the way out.
///
/// **Turning review mode ON** is a promise about every future change: it joins
/// its author's own draft and reaches the folder the team shares only through a
/// proposal somebody reviewed. The domain has to be able to keep that promise,
/// so a domain with no GitHub origin, a virtual domain and a domain whose
/// folder already holds unshared work are each refused `409` in words that name
/// what is in the way.
///
/// **Turning it OFF** ends every actor's private drafts, so it is a question
/// before it is a change. A body with no `folds` key answers the plan - who
/// holds what, which of their drafts are deletions, which paths more than one
/// of them is drafting and which drafts have nowhere to land - and writes
/// nothing at all. A body WITH one carries the answers: `fold` writes that
/// actor's drafts into the folder, `discard` ends them. Every actor the plan
/// names has to be there and nobody else, so nobody's unshared work is decided
/// by omission or by a typo.
///
/// The gate is [`crate::engine::Engine::require_domain_owner`], the same one
/// unregistering a domain goes through: an instance admin, or the owner of a
/// private domain. A caller who may not see the domain is answered exactly as
/// one naming a domain nobody registered.
#[utoipa::path(
    put,
    path = "/api/v1/domains/{domain}/review",
    tag = "domains",
    operation_id = "set_domain_review_mode",
    summary = "Whether this domain reviews changes before they land.",
    description = "An instance admin, or a private domain's owner.\n\nmode \
                   `overlay` turns REVIEW MODE on: every write joins its \
                   author's own draft and the folder the team shares changes \
                   only through a reviewed proposal. It needs a GitHub origin \
                   (a reviewed change has to have somewhere to be proposed), a \
                   folder (so not a virtual domain) and a folder with nothing \
                   unshared in it already - each refused 409 naming what is in \
                   the way.\n\nmode `direct` takes review mode off and ends \
                   every private draft in the domain. WITHOUT a `folds` key \
                   this answers the plan and folds nothing: each actor, their \
                   drafts, which are deletions, which paths more than one of \
                   them is drafting, which drafts have nowhere to land and \
                   which do not fit the team's text. Both ways first merge \
                   each draft the team's change merges into, as a pull does. \
                   WITH a `folds` map it makes the change, and the map has to \
                   name every actor the plan named and nobody else - `fold` \
                   writes that actor's drafts into the folder, `discard` ends \
                   them. An explicit `\"folds\": null` is the absent key, not \
                   an empty answer: a client holding the field as nullable is \
                   saying it has none, which is the question. Two \
                   folded actors at one path, or a folded draft whose address \
                   another engram already holds, refuse before anything is \
                   written, and so does a folded draft that does not fit the \
                   team's text: its author settles it, or discard ends it.\n\nAsking for a mode the domain already has changes \
                   nothing and answers the same way.",
    params(("domain" = String, Path, description = "The registered domain.")),
    request_body = ReviewBody,
    responses(
        (
            status = 200,
            description = "The plan, for a `direct` body with no `folds` key \
                           (`applied` false), or what the change did: `folded` \
                           and `discarded` per actor, `rooms_closed` for the \
                           co-editing rooms it ended, and `review` naming the \
                           mode the domain is in now. Beside an `actor` that \
                           is an account or an agent of the loops with a \
                           display name other than its name stands \
                           `actor_display`, and beside a list of names \
                           `actors` (`contested_paths`, \
                           `contested_addresses`) stands `actors_display`, a \
                           map from each such name to its display name.",
            body = Object,
            example = json!({
                "domain": "eng",
                "mode": "direct",
                "review": "overlay",
                "applied": false,
                "actors": [{
                    "actor": "ada",
                    "entries": 3,
                    "drafts": [
                        { "path": "plan.md", "permalink": "plan", "tombstone": false, "conflict": null },
                        { "path": "notes/gone.md", "permalink": "notes/gone.md", "tombstone": true, "conflict": null },
                        { "path": "assets/deck.png", "kind": "file", "tombstone": false, "conflict": null }
                    ]
                }],
                "contested_paths": [],
                "contested_addresses": []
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
            description = "The caller is neither an instance admin nor this \
                           domain's owner, the request did not echo its CSRF \
                           token, this instance is read-only, or the \
                           trusted-header identity names a disabled account.",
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
            status = 409,
            description = "The domain cannot take the mode asked for: no \
                           GitHub origin, a virtual domain, unshared work in \
                           the folder, an answer that does not cover every \
                           actor holding drafts, a fold two engrams would \
                           come out of, or a folded draft that does not fit \
                           the team's text or whose conflicts could not be \
                           read. Each names the actor; discard always works.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "A `folds` map on an `overlay` body: there are no \
                           drafts to decide about on the way in. An explicit \
                           null is not one, and is served.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn set_review_mode(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<ReviewBody>,
) -> Result<Json<Value>, ApiError> {
    // The same split `remove` makes, for the same reason: who may decide this
    // is the engine's rule, so this surface and the CLI cannot answer it
    // differently, and the one thing the engine cannot see is that an anonymous
    // identity has no account to be anybody's owner, so it is told to log in
    // (401) rather than that it is forbidden (403).
    identity.require_account()?;
    let (mode, confirm) = match (body.mode, body.folds) {
        // Any `folds` MAP, not only a non-empty one: the rule a client reads is
        // "folds are a question about leaving", and an empty map waved through
        // would make it "folds with something in them are". An explicit
        // `"folds": null` is not a map and is the absent key - a client that
        // holds the field as nullable and sends what it holds is saying it has
        // no answers, which is what absence means.
        (ReviewModeArg::Overlay, Some(_)) => {
            return Err(ApiError::unprocessable(
                "folds say what happens to each actor's private drafts, which is a question about \
                 LEAVING review mode: a domain on its way in has none yet. Send mode 'overlay' on \
                 its own"
                    .to_string(),
            ));
        }
        // Turning review on carries no choices, so an absent `folds` is the
        // change rather than a question about it: there is nothing to ask.
        (ReviewModeArg::Overlay, None) => (
            Some(crystalline_core::config::ReviewMode::Overlay),
            ReviewModeConfirm::Confirmed { folds: Vec::new() },
        ),
        (ReviewModeArg::Direct, None) => (None, ReviewModeConfirm::Preview),
        (ReviewModeArg::Direct, Some(folds)) => (
            None,
            ReviewModeConfirm::Confirmed {
                folds: folds
                    .into_iter()
                    .map(|(actor, choice)| {
                        (
                            actor,
                            match choice {
                                FoldArg::Fold => FoldChoice::Fold,
                                FoldArg::Discard => FoldChoice::Discard,
                            },
                        )
                    })
                    .collect(),
            },
        ),
    };
    let report = state
        .engine
        .set_review_mode(&domain, mode, confirm, &identity.scope())
        .await
        .map_err(|e| match e {
            // A domain that cannot take the mode asked for is a state this
            // request meets rather than a request that is malformed: the same
            // 409 `remove` answers its own conflicts with.
            EngineError::Conflict(detail) => ApiError::conflict(detail),
            other => other.into(),
        })?;
    let mut report = report;
    super::display_names::enrich_actors(&state.auth, &mut report).await;
    Ok(Json(report))
}

/// What `PUT /domains/{domain}/visibility` takes.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "Whether the domain is private. `true` closes it to \
                        its owner and the people invited into it; `false` \
                        opens it to every account again and forgets the \
                        membership list.")]
pub struct VisibilityBody {
    /// `true` makes the domain private, `false` makes it shared again.
    #[schema(example = true)]
    pub private: bool,
}

/// `PUT /domains/{domain}/visibility` - make a domain private, or share it
/// with the whole instance again.
///
/// **The two directions are not the same decision, and they are not gated the
/// same way.**
///
/// Making a domain PRIVATE is admin only. It hands the domain an owner - the
/// account that made the call - and drops that account's own membership row,
/// so a shared domain would be *taken* by whoever asked first. There is no
/// owner on a shared domain to ask, so the instance decides.
///
/// Making a domain SHARED again is the owner's to make, or an admin's. The
/// domain already has an owner, that owner already sees everything in it, and
/// opening what they closed takes nothing from anybody who was not already
/// dependent on their goodwill. A MANAGER may do neither: both directions
/// decide who holds the domain, and inviting people and changing their levels
/// is where a manager's authority ends (see [`super::members`]).
///
/// The name is resolved against the ENGINE's registry before the accounts
/// database is touched. The visibility records are keyed by domain name and
/// know nothing about which domains exist, so a typo would otherwise mint an
/// acl row for a domain nobody registered - a private domain with no content,
/// invisible until someone registered that name and found it already closed.
///
/// Refused on a read-only instance like every other mutation on this surface.
/// The membership records are not knowledge, but what they decide is who may
/// read it, and the recovery path is the same `crystalline` CLI the refusal
/// already names.
///
/// Making a domain shared again forgets its membership list: there is no
/// half-private state where the rows survive an opening, and re-closing the
/// domain starts from the owner alone.
///
/// Privatizing a domain that is already private is a no-op, answered `204` like
/// the change itself: the owner it has and every membership row survive
/// untouched. A `PUT` states a visibility, and this one already holds; handing
/// the domain to somebody else is `PUT /domains/{domain}/owner`, which is a
/// verb of its own so that a retried request cannot do it by accident. See
/// [`AuthStore::set_domain_visibility`].
#[utoipa::path(
    put,
    path = "/api/v1/domains/{domain}/visibility",
    tag = "domains",
    operation_id = "set_domain_visibility",
    summary = "Make a domain private, or share it with the instance again.",
    description = "Making a domain PRIVATE is admin only: it gives the domain \
                   an owner - the calling account - and hides it from every \
                   account that is not invited into it. A domain nobody may \
                   see is answered exactly as a domain nobody registered, so a \
                   stranger's request for it is a 404 rather than a \
                   403.\n\nMaking a domain SHARED again is served to the \
                   domain's own owner as well as to an admin: they already see \
                   everything in it, and opening what they closed takes \
                   nothing from anybody.\n\nPrivatizing a domain that is \
                   already private changes nothing: it keeps the owner and the \
                   members it has, and does not become the caller's. Transfer \
                   ownership with PUT /domains/{domain}/owner.\n\nA manager may do neither. It may \
                   invite people and change their levels; deciding who holds \
                   the domain is not one domain's administration to \
                   settle.\n\nMaking a domain shared again forgets its \
                   membership list.\n\nOn a domain GitHub governs, \
                   both directions need manager access: a GitHub admin or \
                   maintainer, or an instance admin. Private means only \
                   the people with access on GitHub read it; shared means \
                   everyone signed in. The membership list is kept there, \
                   and a domain whose readers are set in the environment \
                   answers 409.",
    params(("domain" = String, Path, description = "The registered domain.")),
    request_body = VisibilityBody,
    responses(
        (
            status = 204,
            description = "The visibility is now what was asked for. Answered \
                           for a domain that already held it too: privatizing \
                           an already-private domain changes nothing at all, \
                           its owner and its members included.",
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller may not make this change - not an admin \
                           when privatizing, neither the owner nor an admin \
                           when re-sharing - the request did not echo its CSRF \
                           token, this instance is read-only, or the \
                           trusted-header identity names a disabled account.",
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
            status = 409,
            description = "Who may read this domain is set in the \
                           environment (`CRYSTALLINE_DOMAIN_<NAME>_READERS`).",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn set_visibility(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<VisibilityBody>,
) -> Result<StatusCode, ApiError> {
    if state.engine.github_governs(&domain) {
        return set_governed_visibility(&state, &identity, &domain, body.private).await;
    }
    if body.private {
        let caller = identity.require_admin()?;
        refuse_read_only(&state)?;
        // The registry check, before anything is written to the accounts
        // database. An admin sees every domain, so the scope here only ever
        // refuses a name nobody registered - which is exactly what it is for.
        // It runs AFTER the role gate on purpose: a non-admin is refused
        // without a lookup, so this direction cannot be used to ask whether a
        // hidden domain exists.
        state
            .engine
            .require_domain(&domain, &identity.scope())
            .await?;
        // Privatizing changes who may reach the domain, which is managing it:
        // an admin whose write list leaves it out is refused, by name.
        crate::refuse_off_write_list(&state, &identity, &domain, None).await?;
        state
            .auth
            .set_domain_visibility(&domain, true, caller.name())
            .await
            .map_err(|e| ApiError::store_failure(e.context("setting the domain's visibility")))?;
        crate::readers_changed(&state);
        return Ok(StatusCode::NO_CONTENT);
    }
    // Re-sharing: the owner or an admin. The domain gate comes FIRST here,
    // because this direction has to resolve who the owner is before it can
    // answer, and a stranger asking about a hidden domain must get the 404 an
    // unregistered name gets rather than a 403 that confirms it exists. It
    // also runs ahead of the read-only refusal, the ordering
    // [`refuse_read_only`] documents, so that answer does not move with a
    // setting the caller can observe.
    let caller = identity.require_account()?;
    require_domain_read(&state, &identity, &domain).await?;
    refuse_read_only(&state)?;
    let right = state
        .access
        .right(&identity.scope(), &domain)
        .await
        .map_err(|e| ApiError::hidden(format!("this domain's membership is unreadable: {e:#}")))?;
    if right < DomainRight::Own {
        crate::refuse_off_write_list(&state, &identity, &domain, Some(DomainRight::Own)).await?;
        return Err(ApiError::forbidden(format!(
            "your membership on this domain is {}, and only its owner or an \
             instance admin may share it with everyone again",
            super::member_level_word(right)
        )));
    }
    state
        .auth
        .set_domain_visibility(&domain, false, caller.name.as_str())
        .await
        .map_err(|e| ApiError::store_failure(e.context("setting the domain's visibility")))?;
    crate::readers_changed(&state);
    Ok(StatusCode::NO_CONTENT)
}

/// [`set_visibility`] on a domain GitHub governs, where "who may read" is
/// one switch: everyone signed in, or only the people with access on
/// GitHub.
///
/// * The gates run in the order the rest of this surface uses: an account,
///   the 404 a hidden domain shares with an unregistered name, the
///   read-only refusal, the right, then the environment. A caller who may
///   not see the domain and asks to make it private is answered exactly as
///   for an unregistered name, which for a non-admin is the admin refusal
///   of the plain path.
/// * Both directions need [`DomainRight::Manage`]: a GitHub admin or
///   maintainer, or an instance admin. Nobody holds a domain here, so
///   neither direction hands it to anybody.
/// * A domain defined in the environment applies its readers again on every
///   start, so a change here would not last: it is refused with the
///   variable's name.
/// * Private is recorded through `set_governed_private` under the reserved
///   machine owner's name, never the caller's, and leaves an
///   already-private domain as it is. Shared drops the acl row only: the
///   membership rows stay for the day the App is removed.
async fn set_governed_visibility(
    state: &RestState,
    identity: &Identity,
    domain: &str,
    private: bool,
) -> Result<StatusCode, ApiError> {
    identity.require_account()?;
    if let Err(hidden) = require_domain_read(state, identity, domain).await {
        if private {
            identity.require_admin()?;
        }
        return Err(hidden);
    }
    refuse_read_only(state)?;
    let right = state
        .access
        .right(&identity.scope(), domain)
        .await
        .map_err(|e| ApiError::hidden(format!("this domain's membership is unreadable: {e:#}")))?;
    if right < DomainRight::Manage {
        crate::refuse_off_write_list(state, identity, domain, Some(DomainRight::Manage)).await?;
        return Err(ApiError::forbidden(format!(
            "your access to this domain is {}, and only a GitHub admin or \
             maintainer, or an instance admin, may change who reads it",
            super::member_level_word(right)
        )));
    }
    if let Some(var) = state.engine.env_readers_var(domain) {
        return Err(ApiError::conflict(super::members::env_readers_sentence(
            &var,
        )));
    }
    if private {
        // The reserved name holds the record, as on the connect and env
        // paths: nobody owns a governed domain, and a caller's name here
        // would make it an owner the day the App is removed.
        state
            .access
            .set_governed_private(domain, crate::scope::OWNER_IDENTITY_NAME)
            .await
            .map_err(|e| ApiError::store_failure(e.context("setting the domain's visibility")))?;
    } else {
        state
            .access
            .take_back_governed_private(domain)
            .await
            .map_err(|e| ApiError::store_failure(e.context("setting the domain's visibility")))?;
    }
    crate::readers_changed(state);
    Ok(StatusCode::NO_CONTENT)
}

/// The 409 every github-mode route on this surface answers when no
/// credential is on file: the create handler above and the domain-name
/// peek below share the exact wording, so a client that recognizes one
/// recognizes the other.
fn github_not_ready_conflict() -> ApiError {
    ApiError::conflict(
        "GitHub is not connected on this instance: connect it under \
         Administration > GitHub connection, then register the team domain",
    )
}

/// [`crystalline_remote::validate_repo`], mapped to this surface's 422: the
/// validation itself is shared with the `add_domain` MCP tool and the CLI's
/// `domain add --origin` (`crates/remote/src/github/mod.rs`), so a bad
/// `repo` reads the same refusal wherever it is caught, and only the status
/// mapping is this surface's own.
fn validate_github_repo(repo: &str) -> Result<(), ApiError> {
    crystalline_remote::validate_repo(repo).map_err(|e| ApiError::unprocessable(e.to_string()))
}

/// [`crystalline_remote::validate_repo_path`], mapped to this surface's 422.
fn validate_github_path(path: &str) -> Result<(), ApiError> {
    crystalline_remote::validate_repo_path(path).map_err(|e| ApiError::unprocessable(e.to_string()))
}

/// What `POST /domains/{domain}/rename` takes.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "The new name, and whether the rename stays on this \
                        machine only.")]
pub struct RenameBody {
    /// The domain's new name.
    #[schema(example = "engineering")]
    pub name: String,
    /// Rename on this machine only: the MANIFEST and every link stay as
    /// they are, and only this machine's own records move. Defaults to
    /// `false`, a full rename that also writes the MANIFEST and respells
    /// links in every domain the caller can write.
    #[serde(default)]
    #[schema(example = false)]
    pub local_only: bool,
}

/// `POST /domains/{domain}/rename` - rename a domain: this machine's own
/// name for it always, and everywhere else too unless `local_only` asks to
/// keep the change local.
///
/// A full rename (`local_only: false`, the default) writes the MANIFEST's
/// `domain_name` and respells every link that named an old spelling in the
/// domains the caller can write; a domain the caller can see but not write
/// is left alone and listed under `left_behind`. `local_only: true` moves
/// only this machine's own records - the index row, the accounts database,
/// the `origins/` and `overlays/` state, the provision receipt and the
/// configuration - and touches neither the MANIFEST nor any engram.
///
/// The gates here are an account and [`require_domain_read`], which answers
/// the 404 a hidden or unregistered domain gets; [`Engine::rename_domain`]
/// then applies its own rule - a manager of the domain, its owner or an
/// instance admin, read uncapped by the instance role - and refuses
/// everybody else with a 403 it words itself. So an instance viewer who
/// manages a private domain renames it. The engine takes its own lock for the
/// whole rename; this handler holds none, since a second one here would
/// deadlock against it.
///
/// The response is the engine's own report, unchanged: `{ domain, previous,
/// local_only, manifest_written, manifest_draft, rewritten, left_behind,
/// aliases, shadows, moved }`, plus a `note` when the new name was another
/// domain's canonical name or alias, or when the MANIFEST's frontmatter
/// could not take the new `domain_name` and was left as it was.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/rename",
    tag = "domains",
    operation_id = "rename_domain",
    summary = "Rename a domain, everywhere or on this machine only.",
    description = "An account, then the engine's own rule for who may \
                   rename the domain: a manager of it, its owner or an \
                   instance admin, whatever their instance role. `local_only: true` \
                   touches only this machine's own records; a full rename \
                   also writes the MANIFEST and respells links in every \
                   domain the caller can write, leaving one they can only \
                   read as it is and listing it under `left_behind`.",
    params(("domain" = String, Path, description = "The domain's current name.")),
    request_body = RenameBody,
    responses(
        (
            status = 200,
            description = "The engine's own rename report, unchanged.",
            body = Object,
            example = json!({
                "domain": "engineering",
                "previous": "eng",
                "local_only": false,
                "manifest_written": true,
                "manifest_draft": false,
                "rewritten": [],
                "left_behind": [],
                "aliases": ["eng"],
                "shadows": [],
                "moved": ["index_row", "auth_tables", "config"]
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
            description = "The caller is not a manager of the domain, its \
                           owner or an instance admin, is off their write \
                           list, the request did not echo its CSRF token, \
                           this instance is read-only, or the trusted-header \
                           identity names a disabled account.",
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
            status = 409,
            description = "The new name is already a domain here, another \
                           rename is still running, the domain is defined \
                           by an environment variable, or the index is \
                           shared with another live instance.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "The new name is invalid, or (a full rename only) \
                           the MANIFEST cannot be written here - the detail \
                           says \"This machine only\" runs the rename \
                           instead.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn rename(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
    ApiJson(body): ApiJson<RenameBody>,
) -> Result<Json<Value>, ApiError> {
    refuse_read_only(&state)?;
    identity.require_account()?;
    // The 404 a hidden domain gets; who may rename it is the engine's rule.
    require_domain_read(&state, &identity, &domain).await?;
    let scope = identity.scope();
    match state
        .engine
        .rename_domain(&domain, &body.name, body.local_only, &scope)
        .await
    {
        Ok(report) => Ok(Json(report)),
        // A 409 on this surface, as on create: the request is well formed
        // and the caller may make it, the resource just cannot take it
        // right now. The generic conversion folds `Conflict` into the
        // malformed-request 422 alongside `Invalid`, which is right for
        // most callers of it but wrong here, where a conflict is a 409: every
        // other variant
        // `Engine::rename_domain` raises classifies correctly through it -
        // `Invalid` as 422, `Forbidden` as 403 (the non-owner refusal),
        // `ReadOnly` as 403.
        Err(EngineError::Conflict(detail)) => Err(ApiError::conflict(detail)),
        Err(e) => Err(e.into()),
    }
}

/// `POST /domains/{domain}/rename/finish` - finish a rename the domain's
/// MANIFEST made: respell every link that still uses the old name to the
/// name the MANIFEST declares now, in the domains the caller can write, and
/// answer the rename question. The domain keeps its name on this machine.
///
/// The same gates as [`rename`]: an account and the domain's 404, then the
/// engine's own rule for who may rename it.
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/rename/finish",
    tag = "domains",
    operation_id = "finish_manifest_rename",
    summary = "Finish a rename the domain's MANIFEST made.",
    description = "Respells every link to the domain that still uses the \
                   name its MANIFEST declared before, in each domain the \
                   caller can write, Reflection pages included, and answers \
                   the rename question. Team domains take the rewrites as \
                   local changes. Gated as a rename: a manager of the \
                   domain, its owner or an instance admin.",
    params(("domain" = String, Path, description = "The domain's current name.")),
    responses(
        (
            status = 200,
            description = "What was respelled, and what was left as it is.",
            body = Object,
            example = json!({
                "domain": "eng",
                "from": "eng",
                "to": "platform",
                "rewritten": [{ "domain": "ops", "engrams": 1, "references": 2 }],
                "left_behind": []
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
            description = "The caller may not rename the domain, the request \
                           did not echo its CSRF token, or this instance is \
                           read-only.",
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
            status = 409,
            description = "The domain has no rename waiting for an answer, \
                           another rename is running, or the new name \
                           reaches another domain here.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn finish_manifest_rename(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    refuse_read_only(&state)?;
    identity.require_account()?;
    require_domain_read(&state, &identity, &domain).await?;
    match state
        .engine
        .finish_manifest_rename(&domain, &identity.scope())
        .await
    {
        Ok(report) => Ok(Json(report)),
        // A 409, as for `rename`: the request is well formed, the question
        // just is not open, or another rename holds the slot.
        Err(EngineError::Conflict(detail)) => Err(ApiError::conflict(detail)),
        Err(e) => Err(e.into()),
    }
}

/// `POST /domains/{domain}/rename/keep` - keep the links of a rename the
/// domain's MANIFEST made as they are: the old name stays an alias here and
/// the rename question is closed. Gated as [`finish_manifest_rename`].
#[utoipa::path(
    post,
    path = "/api/v1/domains/{domain}/rename/keep",
    tag = "domains",
    operation_id = "keep_manifest_rename",
    summary = "Keep the links of a rename the domain's MANIFEST made.",
    description = "Closes the rename question and changes nothing else: \
                   links keep the old name, which stays an alias here. \
                   Gated as a rename: a manager of the domain, its owner or \
                   an instance admin.",
    params(("domain" = String, Path, description = "The domain's current name.")),
    responses(
        (
            status = 200,
            description = "The question, answered.",
            body = Object,
            example = json!({
                "domain": "eng",
                "from": "eng",
                "to": "platform",
                "answered": "keep"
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
            description = "The caller may not rename the domain, the request \
                           did not echo its CSRF token, or this instance is \
                           read-only.",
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
            status = 409,
            description = "The domain has no rename waiting for an answer.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn keep_manifest_rename(
    State(state): State<RestState>,
    identity: Identity,
    ApiPath(domain): ApiPath<String>,
) -> Result<Json<Value>, ApiError> {
    refuse_read_only(&state)?;
    identity.require_account()?;
    require_domain_read(&state, &identity, &domain).await?;
    match state
        .engine
        .keep_manifest_rename(&domain, &identity.scope())
        .await
    {
        Ok(answer) => Ok(Json(answer)),
        Err(EngineError::Conflict(detail)) => Err(ApiError::conflict(detail)),
        Err(e) => Err(e.into()),
    }
}

/// The query string `GET /github/domain-name` takes.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GithubDomainNameQuery {
    /// owner/name. Required (an absent or unparseable query string is a
    /// 400 before this handler runs; present and empty or malformed is a
    /// 422 from the handler's own check, the same one a nameless
    /// team-domain create answers).
    #[param(example = "acme/knowledge")]
    pub repo: String,
    /// Branch to read from; defaults to the repository's default branch.
    #[serde(default)]
    #[param(example = "main")]
    pub branch: Option<String>,
    /// Subfolder within the repository the domain would root at.
    #[serde(default)]
    #[param(example = "domains/eng")]
    pub path: Option<String>,
}

/// `GET /github/domain-name` - peek at the `domain_name` a repository's
/// MANIFEST declares, without registering anything.
///
/// Reads `MANIFEST.md` at `path` (the repository root when absent) on
/// `branch` (the repository's default when absent) through the forge, the
/// same read a nameless `POST /domains` (mode `github`) does before it
/// downloads anything. `domain_name` is `null` when the MANIFEST declares
/// none, is missing or cannot be read; `default_name` is what a nameless
/// create falls back to, so a client can show it as a placeholder either
/// way.
///
/// Admin only, the same gate a team-domain create answers to, and a pure
/// read: served on a read-only instance.
#[utoipa::path(
    get,
    path = "/api/v1/github/domain-name",
    tag = "domains",
    operation_id = "github_domain_name",
    summary = "Peek at the domain_name a repository's MANIFEST declares.",
    description = "Admin only, read-only: never registers anything. Reads \
                   the MANIFEST at `path` (the repository root when \
                   absent) on `branch` (the repository's default when \
                   absent) through the forge and reports its `domain_name` \
                   (`null` when it declares none, is missing or cannot be \
                   read) alongside `default_name`, the repository's own \
                   name segment a nameless create falls back to.",
    params(GithubDomainNameQuery),
    responses(
        (
            status = 200,
            description = "What the MANIFEST declares, and the fallback.",
            body = Object,
            example = json!({ "domain_name": "engineering", "default_name": "knowledge" }),
        ),
        (
            status = 400,
            description = "The query string will not parse - `repo` is a \
                           required parameter and an entirely absent one \
                           lands here rather than in the 422 below.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "No identity, or an anonymous one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The caller is not an admin, or the trusted-header \
                           identity names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 409,
            description = "GitHub is not connected on this instance - the \
                           detail points at the settings screen.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "`repo` is present and empty or not owner/name, or \
                           `path` is absolute or holds a `..` segment.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn github_domain_name(
    State(state): State<RestState>,
    identity: Identity,
    ApiQuery(query): ApiQuery<GithubDomainNameQuery>,
) -> Result<Json<Value>, ApiError> {
    identity.require_admin()?;
    let repo = query.repo.trim();
    if repo.is_empty() {
        return Err(ApiError::unprocessable("repo is required, as owner/name"));
    }
    validate_github_repo(repo)?;
    if let Some(path) = query.path.as_deref() {
        validate_github_path(path)?;
    }
    if !state.engine.github_ready().await {
        return Err(github_not_ready_conflict());
    }
    let report = state
        .engine
        .github_domain_name_preview(repo, query.path.as_deref(), query.branch.as_deref())
        .await?;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A visibility write that fails keeps the store's text in the log
    /// only: the caller reads the domain's state and the id to report.
    #[test]
    fn a_failed_private_write_names_the_state_and_not_the_store_text() {
        let cause = "error returned from database: relation \"visibility\" does not exist";
        for rolled_back in [true, false] {
            let api = not_made_private("kb", cause.to_string(), rolled_back);
            assert_eq!(api.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert!(!api.detail.contains("relation"), "{}", api.detail);
            assert!(api.detail.contains("Request id:"), "{}", api.detail);
            assert_eq!(api.cause.as_deref(), Some(cause));
        }
        let shared = not_made_private("kb", cause.to_string(), false);
        assert!(
            shared.detail.contains("REGISTERED AND SHARED"),
            "{}",
            shared.detail
        );
    }

    /// A person on a governed domain is pointed at what the write gate says,
    /// which is linking GitHub, never at an owner who cannot grant it.
    #[test]
    fn the_settle_note_on_a_governed_domain_says_what_the_gate_says() {
        let refused = ApiError::forbidden(crate::LINK_GITHUB_TO_WRITE);
        let note = not_writable_note(true, &refused);
        assert!(note.ends_with(crate::LINK_GITHUB_TO_WRITE), "{note}");
        assert!(!note.contains("owner"), "{note}");
        let note = not_writable_note(false, &refused);
        assert!(note.contains("Ask its owner for write access."), "{note}");
    }

    /// Only a 403's own sentence is passed on, starting with a capital; a
    /// refusal of any other kind carries a cause chain from inside the server,
    /// and gets a plain sentence instead.
    #[test]
    fn the_settle_note_passes_on_only_a_refusal_and_never_a_cause_chain() {
        let below = ApiError::forbidden(
            "your membership on this domain is reader, and editor access is required",
        );
        assert_eq!(
            not_writable_note(true, &below),
            "These drafts cannot be settled here yet. Your membership on this domain is \
             reader, and editor access is required"
        );
        let broken = ApiError::internal("this domain's membership is unreadable: disk: io error");
        for governed in [true, false] {
            let note = not_writable_note(governed, &broken);
            assert!(!note.contains("io error"), "{note}");
            assert!(!note.contains("membership"), "{note}");
            assert_eq!(
                note,
                "These drafts cannot be settled here right now. Try again later."
            );
        }
    }

    /// The machine owner's sentence about a draft not mirrored never reaches
    /// a person over this API; a sentence for her does.
    #[test]
    fn a_draft_warning_is_worded_for_the_reader() {
        let receipt = serde_json::json!({
            "resolved": "plan.md",
            "draft_warning": "the draft of 'plan.md' landed in the index, but this machine \
                              could not mirror it under its state directory (/srv/x), so a \
                              'crystalline reindex --wipe' would lose it",
        });
        let read = warning_for_the_reader("team", receipt);
        assert_eq!(read["draft_warning"], DRAFT_NOT_BACKED_UP);
        assert_eq!(read["resolved"], "plan.md");
        let quiet = warning_for_the_reader("team", serde_json::json!({"resolved": "plan.md"}));
        assert_eq!(quiet.get("draft_warning"), None);
    }

    /// The example's kept entry is a real one: its message is the sentence
    /// `kept_message` words for the same entry, so the document can never
    /// show a sentence no surface prints.
    #[test]
    fn the_status_example_uses_the_real_kept_sentence() {
        use crystalline_remote::state::{BranchKept, KeptKind, QueuedBranch, RetireWhy};
        let doc = serde_json::to_value(crate::openapi_document()).unwrap();
        let example = &doc["paths"]["/api/v1/domains/{domain}/sync"]["get"]["responses"]["200"]["content"]
            ["application/json"]["example"]["kept_branches"][0];
        let entry = QueuedBranch {
            number: 7,
            branch: "crystalline/share-7".to_string(),
            onto: "main".to_string(),
            why: RetireWhy::Merged,
            kept: Some(BranchKept {
                blocked_by: Some(12),
                reason: "GitHub returned an unexpected answer (status 422): Cannot change the base branch because the pull request is part of a stack.".to_string(),
                kind: KeptKind::Base,
            }),
        };
        assert_eq!(
            example["message"].as_str(),
            entry.kept_message().as_deref(),
            "{example}"
        );
        assert_eq!(
            example["reason"],
            entry.kept.as_ref().unwrap().reason.as_str()
        );
        assert_eq!(example["branch"], entry.branch.as_str());
        assert_eq!(example["number"], entry.number);
        assert_eq!(example["onto"], entry.onto.as_str());
        assert_eq!(example["why"], "merged");
        assert_eq!(example["kind"], "base");
        assert_eq!(example["blocked_by"], 12);
    }

    /// Each branch names a remedy that works in the state it leaves, and
    /// only that one: pasting the rolled-back branch's owner route straight
    /// away 404s (nothing is registered), and the not-rolled-back branch
    /// must never claim the domain is shared, since the surviving record
    /// keeps it private to `held` throughout.
    #[test]
    fn the_already_private_conflict_names_a_remedy_that_matches_its_branch() {
        let rolled_back = already_private_conflict("orphaned", "stranger", true);
        assert!(rolled_back.contains("orphaned"), "{rolled_back}");
        assert!(rolled_back.contains("stranger"), "{rolled_back}");
        assert!(rolled_back.contains("rolled back"), "{rolled_back}");
        assert!(
            rolled_back.contains("Register it again"),
            "registering again has to come before the owner route can work: {rolled_back}"
        );
        assert!(
            rolled_back.contains("PUT /domains/{domain}/owner"),
            "{rolled_back}"
        );
        assert!(
            !rolled_back.contains("REGISTERED"),
            "rolled back, so it is not registered at all: {rolled_back}"
        );

        let kept = already_private_conflict("orphaned", "stranger", false);
        assert!(kept.contains("orphaned"), "{kept}");
        assert!(kept.contains("stranger"), "{kept}");
        assert!(
            kept.contains("REGISTERED"),
            "not rolled back, so the domain is still registered: {kept}"
        );
        assert!(
            !kept.contains("SHARED"),
            "the surviving record keeps it private, never shared: {kept}"
        );
        assert!(
            kept.contains("directly"),
            "no re-registration needed, the owner route works right away: {kept}"
        );
        assert!(kept.contains("PUT /domains/{domain}/owner"), "{kept}");
    }

    #[test]
    fn a_field_from_another_mode_is_refused_but_an_empty_one_is_not() {
        assert!(require_absent(&None, "repo", "local").is_ok());
        assert!(require_absent(&Some("  ".to_string()), "repo", "local").is_ok());
        let err = require_absent(&Some("acme/kb".to_string()), "repo", "local").unwrap_err();
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(err.detail.contains("repo"), "{}", err.detail);
    }

    /// A summary row carries the owned count exactly as the route computed it,
    /// null included: "nobody to ask about" is a different sentence from "none
    /// of this is yours", and a row that folded the two would let a picker say
    /// the second when it means the first.
    #[test]
    fn a_summary_row_carries_the_owned_count_or_says_it_does_not_know() {
        let entry = serde_json::json!({
            "domain": "eng",
            "repo": "acme/kb",
            "local_changes": 5,
            "open_proposals": [{ "number": 1 }],
        });
        let row = summarize_origin_domain(&entry, Value::from(2u64));
        assert_eq!(row["local_changes"], 5);
        assert_eq!(row["owned_changes"], 2);
        assert_eq!(row["open_proposals"], 1, "records become counts");

        let unknown = summarize_origin_domain(&entry, Value::Null);
        assert!(
            unknown["owned_changes"].is_null(),
            "the key is present and null: {unknown}"
        );
    }

    /// A reviewing domain's status lists the caller's own draft conflicts after
    /// the folder's, each with `draft: true`. The overview's count is the
    /// folder's alone: a draft conflict is settled from the domain page, and
    /// counting it here would offer a row whose conflict the sync card does not
    /// show.
    #[test]
    fn a_summary_row_counts_only_the_folders_conflicts() {
        let entry = serde_json::json!({
            "domain": "eng",
            "conflicts": [
                { "id": "c1", "path": "a.md" },
                { "id": "d0000001", "path": "b.md", "draft": true },
                { "id": "d0000002", "path": "c.md", "draft": true },
            ],
        });
        let row = summarize_origin_domain(&entry, Value::Null);
        assert_eq!(row["conflicts"], 1, "{row}");
    }

    /// The anonymous viewer has no account, so there is nothing to attribute
    /// the waiting work to.
    #[test]
    fn the_anonymous_viewer_has_no_session_account() {
        assert_eq!(session_account(&Caller::Anonymous), None);
    }

    /// The aggregate the origin verbs answer with is flattened to the one
    /// domain that was asked for, and a failure they collected instead of
    /// raising becomes this request's failure rather than a cheerful 200.
    #[test]
    fn one_domain_is_unwrapped_and_a_collected_failure_is_raised() {
        let report = serde_json::json!({
            "connection": { "connected": true },
            "domains": [{ "domain": "eng", "repo": "acme/kb", "local_changes": 2 }],
            "errors": [],
        });
        let one = single_domain(report, "eng", "reading the origin status").unwrap();
        assert_eq!(one["repo"], "acme/kb");
        assert_eq!(one["local_changes"], 2);
        assert!(!one.contains_key("domains"), "flattened, not nested");

        let failed = serde_json::json!({
            "domains": [],
            "errors": [{ "domain": "eng", "error": "offline" }],
        });
        let err = single_domain(failed, "eng", "the pull").unwrap_err();
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(
            err.detail.contains("the pull") && err.detail.contains("offline"),
            "the detail names what failed and why: {}",
            err.detail
        );

        // Neither a result nor a reason: still a failure, never a 200 with an
        // empty body a client would read as a successful sync.
        let empty = serde_json::json!({ "domains": [], "errors": [] });
        let err = single_domain(empty, "eng", "the pull").unwrap_err();
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
