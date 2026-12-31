//! The JSON API the HTTP endpoint nests at `/api/v1`, the surface the Fluid UI
//! talks to. Handlers pass the engine's own JSON values through unchanged, so
//! the MCP tools and this API stay one source of truth, and every failure is
//! an [`ApiError`] rendered as RFC 9457 problem detail.

// A failed print is a panic, and these crates run in the daemon: use
// `crystalline_core::say_err!` or a log line.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

// The lower crates' modules under the names the moved files already use, so
// every `crate::engine::`, `crate::scope::` (and so on) path in this crate
// resolves exactly as it did in crystalline-service.
pub(crate) use crystalline_engine::{
    changes, domain_view, engine, maintenance, origin, params, review, settings, similar, web_url,
};
// Named only by the unit tests.
#[cfg(test)]
pub(crate) use crystalline_engine::overlay;
pub(crate) use crystalline_identity::{join, scope};

pub mod collab {
    //! Real-time co-editing sessions: one yrs document per open engram, served
    //! over the axum WebSocket route in [`crate::collab::ws`], saved through
    //! the engine's own write path. Sessions are in-memory only - the file
    //! stays the source of truth, and a daemon restart drops sessions by
    //! design (clients rejoin from the saved file).

    pub use crystalline_engine::collab::*;
    pub mod ws;
}

mod archive;
mod auth;
mod automation;
pub mod detach;
mod schemas;
use crystalline_identity::auth_store;
mod account_search;
mod agents_api;
mod discovery;
mod display_names;
mod domain_path;
mod domains;
mod domains_admin;
mod draft_links;
mod engrams;
mod error;
mod events;
mod evolve;
mod evolve_home_move;
mod files;
mod github_app_create;
mod github_identity;
mod github_link;
mod github_settings;
pub mod github_webhook;
mod graph;
mod history;
pub mod host_guard;
mod identity_links;
mod invite_redeem;
mod invites_api;
mod kept;
mod login_throttle;
mod mcp_tokens;
mod members;
mod oauth;
mod oauth_grants;
mod oidc;
pub mod transport_security;
use crystalline_engine::pending;
mod reflection_pages;
mod reflection_takeover;
mod reflections;
pub mod request_id;
#[cfg(test)]
mod test_logs;
#[doc(hidden)]
pub mod usage;
mod users_api;
pub use users_api::live_agent_drafts;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post, put};
use tokio::sync::Semaphore;

pub use auth::{
    AuthCfg, CSRF_HEADER, Caller, Identity, LOGIN_SLOTS, SESSION_COOKIE, SESSION_TTL_SECS,
};
pub use auth_store::*;
pub use error::{
    ApiError, ApiJson, ApiPath, ApiQuery, ConflictDetail, ProblemDetail, REVALIDATE, create_only,
    if_match, if_none_match_matches, maybe_stored_detail, precondition_failed, versioned_etag,
};
use login_throttle::LoginThrottle;
/// The loopback names every tier answers to, shared with `daemon::http_config`
/// so the transport's allow-list and the origin rule's cannot come apart.
#[doc(hidden)]
pub use oauth::ALWAYS_ALLOWED_HOSTS;
pub use oauth::{
    AUTHORIZATION_SERVER_PATH, AUTHORIZATIONS_PATH, AUTHORIZE_PATH, CONSENT_PAGE,
    MAX_OAUTH_CLIENTS, MAX_REGISTER_BYTES, MAX_TOKEN_BYTES, OauthError, OauthServer, OriginRule,
    PROTECTED_RESOURCE_PATH, REGISTER_PATH, REGISTRATION_BURST, REGISTRATION_WINDOW, REVOKE_PATH,
    RegistrationLimiter, TOKEN_PATH, redirect_matches, redirect_uri_problem, resource_metadata_url,
    well_known_routes,
};
pub use oidc::{OidcClaims, OidcClient, OidcSettings};

use crate::engine::Engine;
use crate::scope::{DomainAccess, DomainRight};

/// The OpenAPI 3.1 document for this surface, assembled from the
/// `#[utoipa::path]` annotation on every handler.
///
/// `info.version` is the *API* version, pinned to `v1` to match the `/api/v1`
/// mount, rather than the crate version utoipa would otherwise take from
/// `Cargo.toml`. That is what makes the committed snapshot survive a release:
/// bumping the workspace version must not rewrite an artifact the UI's client
/// generator is compiled against, and the crate version is already reported by
/// `GET /auth/me` for the client that wants it.
#[derive(utoipa::OpenApi)]
#[openapi(
    info(
        title = "Crystalline Fluid API",
        version = "v1",
        description = "The JSON API the Crystalline daemon mounts at `/api/v1` \
                       on its HTTP endpoint (127.0.0.1:7411 by default), the \
                       surface the Fluid UI talks to. Reading is \
                       open to any signed-in viewer; writing content needs an \
                       editor account and the `If-Match` token of the version \
                       being replaced, and account management needs an \
                       admin.\n\nEvery path but `/auth/login`, `/auth/logout`, \
                       `/auth/me`, `/auth/setup`, `/auth/providers`, \
                       `/oauth/register`, `/oauth/authorize`, \
                       `/oauth/token` and the \
                       two `/auth/oidc/*` routes is closed by default: a \
                       request that \
                       carries no identity is answered 401 ahead of routing, so \
                       an unauthenticated caller never learns which paths \
                       exist. Every failure is an RFC 9457 problem detail sent \
                       as `application/problem+json`.\n\nThe payloads marked as \
                       generic objects are the engine's own JSON, passed \
                       through unchanged so this API and the MCP tools stay one \
                       source of truth; each carries an example of the shape it \
                       answers with.",
        license(name = "MPL-2.0"),
    ),
    tags(
        (name = "meta", description = "The API's description of itself."),
        (name = "auth", description = "Sessions and the capability probe."),
        (name = "domains", description = "Which domains this instance serves and what each holds."),
        (name = "engrams", description = "Listing, reading and writing engrams."),
        (name = "discovery", description = "Search, vocabulary, context and recent activity."),
        (name = "graph", description = "The neighborhood graph around an anchor."),
        (name = "attachments", description = "The files an engram carries: bytes in, bytes out, and what a domain holds."),
        (name = "maintenance", description = "The consolidation queue: what the knowledge needs next. Read-only."),
        (name = "reflection", description = "A domain's Reflection: documents for people, their threads and the reflect queue."),
        (name = "history", description = "The versions of an engram or a Reflection page on GitHub, and bringing one back."),
        (name = "events", description = "Live changes to the knowledge, as one server-sent event stream per tab."),
        (name = "users", description = "Account management. Admin only."),
        (name = "agents", description = "The agents of the loops and their tokens. Admin only."),
        (name = "invites", description = "Invite links: made by admins, and by private domains' owners and managers where the instance allows it."),
        (name = "settings", description = "Instance settings. Admin only."),
        (name = "oauth", description = "OAuth 2.1 for MCP clients: dynamic registration, and the authorization code flow the metadata documents advertise."),
    ),
    paths(
        openapi_json,
        auth::login,
        auth::logout,
        auth::me,
        auth::setup,
        oidc::login,
        oidc::callback,
        oidc::providers,
        domains::list,
        domains_admin::create,
        domains_admin::remove,
        domains_admin::rename,
        domains_admin::finish_manifest_rename,
        domains_admin::keep_manifest_rename,
        domains_admin::github_domain_name,
        domains_admin::set_review_mode,
        domains_admin::drafts,
        domains_admin::set_visibility,
        members::list,
        members::set_member,
        members::remove_member,
        members::set_owner,
        members::list_reflection_collaborators,
        members::set_reflection_collaborator,
        members::remove_reflection_collaborator,
        automation::read,
        kept::list,
        kept::read,
        kept::download,
        kept::remove,
        domains_admin::sync_status,
        domains_admin::sync_now,
        domains_admin::skip_reflection_restore,
        reflection_takeover::status,
        reflection_takeover::start,
        reflection_takeover::cancel,
        reflection_takeover::resolve,
        reflection_takeover::list,
        evolve_home_move::status,
        evolve_home_move::start,
        evolve_home_move::cancel,
        evolve_home_move::list,
        domains_admin::sync_summary,
        domains_admin::share_changes_preview,
        domains_admin::share_now,
        domains_admin::share_status,
        domains_admin::withdraw_proposal,
        domains_admin::conflict_detail,
        domains_admin::resolve_conflict,
        domains_admin::list_draft_conflicts,
        domains_admin::get_draft_conflict,
        domains_admin::resolve_draft_conflict,
        domains_admin::list_domain_changes,
        domains_admin::get_domain_change,
        domains_admin::discard_domain_changes,
        archive::download,
        archive::preview,
        archive::import,
        files::list,
        files::read,
        files::write,
        files::remove,
        domains::tree,
        domains::manifest,
        domains::save_manifest,
        domains::set_domain_policies,
        engrams::list,
        engrams::detail,
        engrams::inbound,
        history::list,
        history::version,
        history::restore,
        engrams::create,
        engrams::save,
        engrams::retire,
        engrams::move_action,
        engrams::remove,
        engrams::validate,
        crate::collab::ws::join,
        crate::collab::ws::join_reflection,
        discovery::search,
        discovery::vocabulary,
        discovery::context,
        discovery::activity,
        graph::graph,
        evolve::queue,
        evolve::acknowledge,
        evolve::unacknowledge,
        reflections::domains,
        reflections::status,
        reflections::tree,
        reflections::read,
        reflections::save,
        reflections::remove,
        reflections::move_to,
        reflections::disclose,
        reflections::threads,
        reflections::open,
        reflections::step,
        reflections::queue,
        reflections::review,
        reflections::summary,
        reflections::search,
        reflections::assets,
        reflections::asset_read,
        reflections::asset_write,
        reflections::asset_remove,
        reflections::asset_move,
        reflection_pages::settings,
        reflection_pages::retire,
        reflection_pages::restore,
        reflection_pages::mark_stale,
        reflection_pages::clock,
        reflection_pages::missed,
        events::stream_events,
        account_search::search,
        users_api::list,
        users_api::create,
        users_api::update,
        users_api::bulk,
        users_api::update_me,
        users_api::reset_password,
        users_api::remove,
        users_api::discard_drafts,
        github_settings::status,
        github_settings::access,
        github_settings::connect,
        github_settings::token,
        github_settings::disconnect,
        github_identity::status,
        github_identity::connect,
        github_identity::token,
        github_identity::disconnect,
        github_app_create::manifest,
        github_app_create::created,
        github_app_create::setup,
        github_link::status,
        github_link::start,
        github_link::callback,
        github_link::go,
        github_link::unlink,
        github_webhook::receive,
        users_api::unlink_github,
        users_api::get_one,
        users_api::get_writes,
        users_api::set_writes,
        agents_api::list,
        agents_api::create,
        agents_api::remove,
        agents_api::issue_token,
        agents_api::revoke_token,
        invites_api::list,
        invites_api::create,
        invites_api::revoke,
        invite_redeem::confirm,
        invite_redeem::redeem,
        mcp_tokens::list,
        mcp_tokens::issue,
        mcp_tokens::rotate,
        mcp_tokens::revoke,
        oidc::start_link,
        oauth::register,
        oauth::authorize,
        oauth::authorization,
        oauth::decide,
        oauth_grants::list,
        oauth_grants::revoke,
        oauth::token,
        oauth::revoke,
        identity_links::list,
        identity_links::unlink,
        draft_links::mint,
        draft_links::list,
        draft_links::revoke,
        draft_links::accept,
        draft_links::join,
        draft_links::leave,
    ),
    components(schemas(
        ProblemDetail,
        ConflictDetail,
        schemas::User,
        schemas::SignInKind,
        schemas::Role,
        domains::SaveManifestBody,
        domains::ManifestResponse,
        domains::ManifestSections,
        domains::RoutingSource,
        domains::ProvisioningView,
        domains::ProvisioningArtifactView,
        domains::ProvisioningDeclView,
        domains::ManifestProblem,
        domains::TagAliasesView,
        domains::TagAliasDeclView,
        domains::PolicyView,
        domains::SetPoliciesBody,
        domains_admin::CreateDomainBody,
        domains_admin::Readers,
        domains_admin::RenameBody,
        domains_admin::FoldArg,
        domains_admin::ReviewBody,
        domains_admin::ReviewModeArg,
        domains_admin::VisibilityBody,
        schemas::MemberLevel,
        schemas::ReflectionLevel,
        schemas::DomainMember,
        members::MembersResponse,
        members::MemberBody,
        members::OwnerBody,
        schemas::ReflectionGrant,
        schemas::GithubPerson,
        schemas::ClosedDomain,
        members::ReflectionCollaboratorsResponse,
        members::Governance,
        members::ReflectionCollaboratorBody,
        members::GrantLevel,
        domains_admin::ShareBody,
        domains_admin::WithdrawBody,
        domains_admin::ResolveBody,
        schemas::DraftConflictKind,
        schemas::DraftConflictEntry,
        schemas::DraftConflictsResponse,
        schemas::DraftConflictSides,
        schemas::DraftResolveReceipt,
        archive::ArchiveEntryReport,
        archive::ArchiveReport,
        archive::ArchiveNotTaken,
        archive::ArchiveNotTakenReason,
        files::AttachmentView,
        files::AttachmentsResponse,
        files::UploadedAttachment,
        engrams::CreateEngramBody,
        engrams::SaveEngramBody,
        engrams::RetireBody,
        engrams::MoveBody,
        engrams::ValidateBody,
        engrams::ValidateFinding,
        engrams::ValidateResponse,
        auth::LoginBody,
        auth::LoginResponse,
        auth::LogoutResponse,
        auth::MeResponse,
        auth::UpdateCheck,
        auth::UpdateCheckOff,
        auth::UpdateInstall,
        auth::UpdateLastCheck,
        auth::SetupBody,
        oidc::StartLinkResponse,
        oidc::ProvidersResponse,
        oidc::OidcProviderView,
        schemas::IdentityLink,
        identity_links::IdentityLinksResponse,
        schemas::OverlayGrant,
        draft_links::MintBody,
        draft_links::MintedLinkResponse,
        draft_links::TokenBody,
        draft_links::LeaveBody,
        draft_links::AcceptedDraft,
        account_search::AccountHit,
        account_search::AccountSearchResponse,
        users_api::CreateBody,
        users_api::PatchBody,
        users_api::MyProfileBody,
        users_api::PasswordBody,
        users_api::UserResponse,
        users_api::UsersResponse,
        users_api::StateFilter,
        users_api::KindFilter,
        users_api::SortColumn,
        users_api::SortDir,
        users_api::UserDetailResponse,
        users_api::DraftCount,
        users_api::WritesResponse,
        users_api::WritesBody,
        schemas::Agent,
        schemas::AgentLoops,
        schemas::AgentToken,
        schemas::AgentTokenState,
        agents_api::AgentsResponse,
        agents_api::CreateAgentBody,
        agents_api::CreatedAgentResponse,
        agents_api::IssueAgentTokenBody,
        agents_api::IssuedAgentTokenResponse,
        schemas::Invite,
        schemas::InviteState,
        invites_api::InvitesResponse,
        invites_api::CreateInviteBody,
        invites_api::CreatedInviteResponse,
        invite_redeem::ConfirmBody,
        invite_redeem::ConfirmResponse,
        invite_redeem::InviteSignIn,
        invite_redeem::RedeemBody,
        invite_redeem::RedeemOutcome,
        invite_redeem::RedeemResponse,
        github_settings::TokenBody,
        github_settings::GithubStatusResponse,
        github_settings::GithubAccessResponse,
        github_settings::GithubPendingView,
        github_settings::GithubAppView,
        github_identity::GithubIdentityResponse,
        github_app_create::GithubAppManifestBody,
        github_app_create::GithubAppManifestResponse,
        github_link::GithubLinkResponse,
        github_link::StartGithubLinkResponse,
        github_link::GithubUnlinkResponse,
        schemas::McpTokenInfo,
        mcp_tokens::IssueBody,
        mcp_tokens::IssuedTokenResponse,
        oauth::RegisterBody,
        oauth::RegisteredClient,
        oauth::OauthErrorBody,
        oauth::AuthorizationView,
        oauth::DecisionBody,
        oauth::Decision,
        oauth::DecisionResponse,
        schemas::OauthGrantInfo,
        schemas::OauthGrantEnded,
        schemas::OauthGrantEndReason,
        oauth::TokenForm,
        oauth::RevokeForm,
        oauth::TokenResponse,
        reflections::SaveReflectionBody,
        reflections::MoveReflectionBody,
        reflections::DiscloseReflectionBody,
        reflections::OpenThreadBody,
        reflections::ThreadStepBody,
        reflections::ReflectionAssetsResponse,
        automation::AutomationResponse,
        automation::LoopState,
        automation::LoopRun,
        automation::LoopRunUsage,
        automation::LoopDelivery,
        automation::LoopRunning,
        kept::KeptTextEntry,
        kept::KeptTextsResponse,
        kept::KeptTextResponse,
        reflections::UploadedReflectionAsset,
        reflections::MoveReflectionAssetBody,
        reflection_pages::ReflectionPageRef,
        reflection_pages::ReflectionChainPage,
        reflection_pages::ReflectionPactFile,
        reflection_pages::ReflectionPageFinding,
        reflection_pages::ReflectionRetirement,
        reflection_pages::ReflectionRefreshRequested,
        reflection_pages::ReflectionPageView,
        reflections::ReflectionDoc,
        reflection_pages::ReflectionSettingsBody,
        reflection_pages::ReflectionSettingsReceipt,
        reflection_pages::RetireReflectionBody,
        reflection_pages::RetiredReflection,
        reflection_pages::RestoreReflectionBody,
        reflection_pages::RestoredReflection,
        reflection_pages::MarkStaleBody,
        reflection_pages::MarkedStale,
        reflection_pages::ReflectionPartOf,
        reflection_pages::ReflectionPageClock,
        reflection_pages::ReflectionClockResponse,
        reflection_pages::MissedReflectionPage,
        reflection_pages::MissedReflectionPages,
        schemas::EngramChanged,
        schemas::DomainChanged,
        schemas::ChangeKind,
        schemas::MovedFrom,
        schemas::ReflectionChanged,
        schemas::ReflectionChangeKind,
    )),
)]
struct ApiDoc;

/// This surface's OpenAPI document.
///
/// One definition with two consumers: the `openapi_json` route serves it, and
/// `crates/service/tests/rest/openapi_snapshot.rs` compares it against the committed
/// `openapi/fluid-v1.json` the UI generates its client types from. Neither can
/// drift from the annotations without the other noticing.
pub fn openapi_document() -> utoipa::openapi::OpenApi {
    <ApiDoc as utoipa::OpenApi>::openapi()
}

/// What every REST handler is given: the one shared engine the daemon owns,
/// the one auth store this process holds open, and the auth settings resolved
/// at startup. Cheap to clone; axum clones it per request.
#[derive(Clone)]
pub struct RestState {
    /// The engine backing every request, shared with the MCP router.
    pub engine: Arc<Engine>,
    /// The one users-and-sessions store this process holds open. Shared rather
    /// than opened per request: it serializes its own database access, so a
    /// second store would only add handles on one small file.
    pub auth: Arc<AuthStore>,
    /// The private-domain resolver this surface asks before it serves anything
    /// a domain name addresses. Over the same store as `auth` above, and the
    /// same resolver the engine holds, so a membership change takes effect on
    /// the next request rather than at the next restart and both layers cannot
    /// answer differently.
    pub access: Arc<DomainAccess>,
    /// The auth settings as of startup. See [`AuthCfg`].
    pub auth_cfg: AuthCfg,
    /// The OAuth surface, when `auth.oauth` is on. `None` is every instance
    /// that has not turned it on, and the routes read this option rather than
    /// the setting, so a running daemon serves the tier it came up in. See
    /// `oauth`.
    pub oauth: Option<Arc<OauthServer>>,
    /// The single sign-on relying party, when `auth.oidc` names a usable
    /// provider. `None` is an instance with local accounts only, which is
    /// every instance until someone configures one. Resolved at startup with
    /// the rest of `auth.*`, so a running daemon serves the provider it came
    /// up with. See `oidc`.
    pub oidc: Option<Arc<OidcClient>>,
    /// The open co-editing sessions, one registry for this process: the
    /// collab upgrade route joins rooms in it, and every save it makes goes
    /// back through the engine above.
    pub collab: Arc<crate::collab::session::CollabSessions>,
    /// The GitHub App web-flow links in flight, one store for this process.
    /// See [`github_link`].
    pub(crate) github_links: Arc<github_link::GithubLinkFlows>,
    /// The GitHub App manifest forms handed out and not yet come back, one
    /// store for this process. See [`github_app_create`].
    pub(crate) github_app_manifests: Arc<github_app_create::GithubAppManifests>,
    /// The path this instance is served under, from `service.public_url`:
    /// every cookie is scoped to it, so two instances on one host keep
    /// separate sessions, and the sign-in landing and `return_to` are built
    /// under it. The root where the key has no path.
    pub base_path: crystalline_core::base::BasePath,
    /// The one-time token that lets a non-local caller reach
    /// `POST /auth/setup`, generated once per `serve` process and only for a
    /// non-loopback bind. `None` means the token path is closed: there is no
    /// token, so no non-local caller can create the first admin and the
    /// refusal says so rather than pointing at a secret that does not exist.
    /// Set through [`RestState::with_setup_token`].
    setup_token: Option<String>,
    /// Caps how many password verifications run at once. See
    /// [`LOGIN_SLOTS`].
    login_slots: Arc<Semaphore>,
    /// The bound on password guessing at `POST /auth/login`, resolved at
    /// startup from `auth.login.*` like the rest of the auth settings. See
    /// [`login_throttle`].
    login_throttle: Arc<LoginThrottle>,
    /// The bound on trying invite tokens at `POST /invites/confirm` and
    /// `POST /invites/redeem`, keyed by peer address, on the login
    /// throttle's settings. See [`invite_redeem`].
    invite_throttle: Arc<LoginThrottle>,
    /// The per-caller budget of `GET /accounts/search`. See [`account_search`].
    search_limiter: Arc<account_search::SearchLimiter>,
    /// The daemon's shutdown signal, which every open event stream ends on:
    /// a stream that outlived the drain would hold `axum::serve`'s graceful
    /// shutdown until its browser hung up. `None` on a router built by a
    /// test or a caller with no daemon behind it, where a stream simply
    /// ends when its connection does. Private like `setup_token`; the
    /// `events` module is a child of this one and reads it.
    shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    /// The open event streams, counted against their caps. One count for the
    /// whole process: every clone of this state shares it. See
    /// [`events::STREAMS_PER_ACCOUNT`].
    streams: Arc<events::StreamSlots>,
    /// How many GitHub webhook deliveries are read and handled at once. One
    /// count for the whole process. See [`github_webhook::CONCURRENT`].
    pub(crate) webhook_slots: Arc<Semaphore>,
    /// The daemon's update facts for a given `update.check` setting, asked
    /// per request so a changed setting shows on the next probe. Only
    /// `GET /auth/me` reads it, for an admin (S28, S29). `None` on a router
    /// with no daemon behind it, which then never names an update. Set
    /// through [`RestState::with_update`].
    update: Option<UpdateFactsSource>,
}

/// Where the REST surface reads the daemon's update facts from: called with
/// the live `update.check` setting, it answers what the ctl `update_facts`
/// answer would, the last check already in the shape that may leave the
/// daemon. A function rather than the daemon's state, since this crate never
/// reaches the daemon.
pub type UpdateFactsSource =
    Arc<dyn Fn(bool) -> crystalline_core::update::UpdateFacts + Send + Sync>;

impl RestState {
    /// Assemble the state, resolving and validating the auth settings out of
    /// the engine's config. Fails when `auth.trusted_header` is not a usable
    /// HTTP header name, and when both header modes are configured at once:
    /// the HTTP surface then refuses to come up, naming the settings, rather
    /// than serving with a header that silently never matches or with two
    /// answers to one question. The daemon itself keeps running and keeps
    /// serving MCP over its socket; see `daemon::run`.
    pub fn new(
        engine: Arc<Engine>,
        auth: Arc<AuthStore>,
        allowed_hosts: &[String],
    ) -> anyhow::Result<RestState> {
        let config = engine.config();
        let auth_cfg = AuthCfg::resolve(&config, &engine.auth_mcp_state())?;
        // Read here with the rest of `auth.*`, so the throttle a running
        // daemon applies is the one it came up with.
        let login_free_attempts = config.auth_login_free_attempts();
        let login_max_delay = config.auth_login_max_delay();
        let oidc = OidcClient::new(&config)?;
        let oauth = OauthServer::new(&config, engine.auth_oauth(), allowed_hosts);
        if oauth.is_some() {
            // The registrations nobody used, collected once at startup as well
            // as at every registration: an instance nobody connects to again
            // would otherwise keep its abandoned rows forever. Detached; see
            // [`oauth::prune_at_start`].
            oauth::prune_at_start(auth.clone());
        }
        // The JSON API's resolver asks the engine's own governor, so it
        // answers from the same GitHub snapshots as every other surface.
        let access =
            Arc::new(DomainAccess::new(auth.clone()).with_governor(engine.knowledge_governor()));
        let collab = crate::collab::session::CollabSessions::new(engine.clone());
        // The engine closes co-editing rooms itself when it unregisters a
        // domain, whichever surface asked for the removal, so it needs the
        // registry this state has just built. A `Weak` handle: see
        // `Engine::set_collab_sessions`.
        engine.set_collab_sessions(&collab);
        Ok(RestState {
            base_path: crate::settings::base_path(&config),
            collab,
            engine,
            github_links: Arc::default(),
            github_app_manifests: Arc::default(),
            oauth,
            oidc,
            access,
            auth,
            auth_cfg,
            setup_token: None,
            login_slots: auth::login_slots(),
            login_throttle: Arc::new(LoginThrottle::new(login_free_attempts, login_max_delay)),
            invite_throttle: Arc::new(LoginThrottle::new(login_free_attempts, login_max_delay)),
            search_limiter: Arc::default(),
            shutdown: None,
            streams: Arc::new(events::StreamSlots::default()),
            webhook_slots: Arc::new(Semaphore::new(github_webhook::CONCURRENT)),
            update: None,
        })
    }

    /// Hand this state the process's one-time setup token, or `None` to leave
    /// the token path closed.
    ///
    /// A builder rather than a parameter on [`RestState::new`] so the call
    /// sites that have no token to offer - every test state, and any future
    /// caller - stay as they are, and so the token is visibly opt-in at the one
    /// place that has it: `run_serve`, which generates it once, for a
    /// non-loopback bind on an instance that has no account yet, and prints it
    /// once.
    ///
    /// A blank token is stored as no token. Nothing generates one today, but a
    /// token nobody could type is not a token, and the handler that compares it
    /// would otherwise be handed a value that matches a caller who sends
    /// nothing at all - see `auth::authorize_setup`, which fails closed on it a
    /// second time rather than trusting this to be the only way the field is
    /// ever set.
    pub fn with_setup_token(mut self, token: Option<String>) -> RestState {
        self.setup_token = token.filter(|token| !token.trim().is_empty());
        self
    }

    /// Hand this state the daemon's shutdown watch. A builder for the reason
    /// `with_setup_token` is one: every test state stays as it is.
    pub fn with_shutdown(mut self, shutdown: tokio::sync::watch::Receiver<bool>) -> RestState {
        self.shutdown = Some(shutdown);
        self
    }

    /// Hand this state the daemon's update facts, which `GET /auth/me` names
    /// an available update from for an admin. A builder for the reason
    /// `with_setup_token` is one: every test state stays as it is.
    pub fn with_update(mut self, update: UpdateFactsSource) -> RestState {
        self.update = Some(update);
        self
    }

    /// What an admin is told about updating, from one read of the daemon's
    /// facts: the release on offer, rendered, and the state of the daily
    /// check. Both are `None` without a daemon's facts. The release is
    /// `None` as well when [`crystalline_core::update::offer`] offers
    /// nothing for the facts, the live `update.check` and
    /// `update.min_age_hours` and this server's own version.
    pub(crate) fn update_news(&self) -> (Option<String>, Option<auth::UpdateCheck>) {
        let Some(source) = self.update.as_ref() else {
            return (None, None);
        };
        let (check, min_age_hours) = self.engine.update_settings();
        let facts = source(check);
        let Some(current) = crystalline_core::version::Precedence::parse(crystalline_core::VERSION)
        else {
            return (None, Some(auth::UpdateCheck::from_facts(&facts, None)));
        };
        let available = crystalline_core::update::offer(
            &facts,
            &current,
            crystalline_core::time::now(),
            min_age_hours,
        )
        .map(|version| version.render());
        let state = auth::UpdateCheck::from_facts(&facts, Some(&current));
        (available, Some(state))
    }

    /// The process's one-time setup token, if it has one. Read by
    /// [`auth::setup`] alone, and never rendered into a response: see the
    /// handler for what it is compared with and why the comparison is
    /// constant-time.
    pub(crate) fn setup_token(&self) -> Option<&str> {
        self.setup_token.as_deref()
    }

    /// Hold the domain-admin lock for the whole of a create or an unregister.
    ///
    /// The lock itself lives on the engine ([`Engine::domain_admin`]), which is
    /// what makes this serialization real rather than surface-local: an
    /// unregistration over MCP takes the same lock, so a REST create and an
    /// agent's removal of the same name can no longer interleave. What it does
    /// NOT close is a bare `domain_add_local`/`domain_add_virtual`/`origin_add`
    /// racing a removal: those verbs take no lock of their own, and closing
    /// that needs a per-name lock inside the engine (see
    /// `Engine::domain_remove`'s known race).
    ///
    /// Deliberately NOT the join fence below. A team-domain create downloads
    /// and indexes a repository inside the request, which can run for
    /// minutes, and fencing co-editing joins for that long would hang every
    /// editor on the instance over a registration that closes no rooms. A
    /// create never sweeps anything, so it has no join window to close.
    pub(crate) async fn domain_admin(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.engine.domain_admin().await
    }

    /// The pass a collab upgrade holds across its join, so a join and an
    /// unregistration of the same domain cannot interleave. The fence's other
    /// half is raised inside [`Engine::unregister_domain`]; see
    /// [`Engine::fence_joins`] for the argument. The guard is dropped as soon
    /// as the join returns, never held across the socket's life.
    pub(crate) async fn join_pass(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.engine.join_pass().await
    }

    /// Run `work` holding one of the [`LOGIN_SLOTS`] password-work permits.
    ///
    /// The semaphore is deliberately not exposed itself: password work is the
    /// only thing it may gate, and a handler that hashes has to go through here
    /// rather than reach for the field. See [`auth::with_login_slot`] for what
    /// the cap is for and why the admin routes share the login one instead of
    /// getting a second.
    pub(crate) async fn with_login_slot<F: std::future::Future>(
        &self,
        work: F,
    ) -> Result<F::Output, ApiError> {
        auth::with_login_slot(&self.login_slots, work).await
    }

    /// The account-search budget, for the one handler that consults it.
    pub(crate) fn search_limiter(&self) -> &account_search::SearchLimiter {
        &self.search_limiter
    }

    /// The login throttle, for the one handler that consults it.
    pub(crate) fn login_throttle(&self) -> &LoginThrottle {
        &self.login_throttle
    }

    /// The invite-token throttle, for the two redemption handlers.
    pub(crate) fn invite_throttle(&self) -> &LoginThrottle {
        &self.invite_throttle
    }
}

/// The largest request body this API accepts, in bytes.
///
/// Set explicitly rather than left to axum's 2 MiB default, and set generously,
/// because the body that matters here is one engram's markdown: a domain in the
/// wild holds documents far past a megabyte (the semantic-search spill this
/// project chased was provoked by exactly those), and a default that let such
/// an engram be read but not saved back would fail at the worst moment - after
/// its author had edited it. Ten mebibytes is comfortably past the largest
/// document anyone writes by hand and still small enough that a hostile body
/// cannot make this process reserve serious memory.
///
/// A body over the limit is refused with 413 before a handler runs, in
/// problem+json like every other failure here: `ApiJson` re-renders axum's
/// rejection and keeps the status it chose.
///
/// **Three other surfaces read this number, so it is not local to the REST
/// API any more.** `daemon::http_config` hands it to rmcp as the
/// streamable-HTTP transport's `max_request_body_bytes`, so an engram written
/// through an MCP tool call meets the same boundary as one saved through
/// `/api/v1` (rmcp refuses in its own words there, `413 Payload Too Large:
/// request body exceeds {max} bytes`, rather than in problem+json).
/// `collab::ws::WS_MAX_MESSAGE_BYTES` sits a megabyte above it, so a
/// collaborative edit that can be saved can also be transmitted. And
/// `fluid/nginx.conf.template` sets `client_max_body_size` to match, guarded
/// by `crates/service/tests/rest/nginx_body_cap.rs` because nginx cannot read a Rust constant.
/// Changing this value moves the first two by construction; the third is the
/// one that needs the template edited with it.
///
/// Two routes are deliberately exempt, and only two: the archive preview and
/// import carry a whole domain rather than one document. See
/// [`ARCHIVE_BODY_BYTES`].
pub const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

/// The largest request body a tool call may carry, 15 MiB: MCP over HTTP and
/// the remote `ctl` route, the two doors an agent's `write_engram` or
/// `write_reflection` reaches this server through.
///
/// A file an agent uploads travels as base64 inside the JSON body. The file
/// cap stays `crystalline_core::MAX_ATTACHMENT_BYTES` (10 MiB), and 10 MiB as
/// base64 is `4 * ceil(10 MiB / 3)` = 13,981,016 bytes (13.33 MiB), which with
/// the JSON-RPC or ctl envelope does not fit under [`MAX_BODY_BYTES`]. 15 MiB
/// leaves 1.6 MiB for the envelope and the other arguments. REST keeps
/// [`MAX_BODY_BYTES`]: its upload routes take the file as raw bytes, and
/// `fluid/nginx.conf.template` is guarded against that number only.
pub const MAX_TOOL_BODY_BYTES: usize = 15 * 1024 * 1024;

/// The largest request body the archive preview and import accept, 64 MiB.
///
/// A separate number because those two routes carry a different kind of body:
/// not one person's document but a whole domain, MANIFEST, engrams and
/// `assets/` attachments together, as one zip. Under [`MAX_BODY_BYTES`] the
/// archive was a one-way door - a single incompressible attachment at the
/// attachment ceiling (10 MiB, `crystalline_core::MAX_ATTACHMENT_BYTES`)
/// exports to a zip just past 10 MiB and could then never be imported again,
/// which is exactly the round trip the attachment feature promises.
///
/// Applied per route with `DefaultBodyLimit` rather than by raising the number
/// above: axum takes the innermost limit, so every other route, the MCP
/// streamable-HTTP transport and the collab socket keep the general ceiling
/// untouched. The route is admin-only and CSRF-guarded, the decompression it
/// feeds is metered against the archive module's own `MAX_TOTAL_BYTES` and
/// runs on the blocking pool, so the cost of the larger body is bounded memory
/// on a route nobody anonymous can reach.
///
/// `fluid/nginx.conf.template` gives the same two paths their own
/// `client_max_body_size`, guarded by `crates/service/tests/rest/nginx_body_cap.rs`.
pub const ARCHIVE_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Build the REST router. Mounted with `nest("/api/v1", ...)`, so the paths
/// here are relative to that prefix and the fallback below only ever answers
/// for unknown paths under it.
///
/// `auth::guard` is layered over the whole thing, fallback included, so
/// identity resolution, the CSRF check and the closed-by-default rule apply to
/// every path under the mount - including the ones later tasks add, which are
/// guarded the moment they are registered. Every route therefore belongs
/// *above* the `.layer` call: axum only wraps what was declared before it, so a
/// route added below would serve unguarded.
///
/// The routes sit behind one more step that runs BEFORE they are matched:
/// `domain_path::localize_domain_path` spells a domain named in the path by
/// its canonical name or an alias as its local name. A `Router::layer` runs
/// after routing, when the path parameters are already captured, so the
/// routes are served as a whole, as the fallback of an outer router that
/// holds nothing else: the layer on that outer router runs once its fallback
/// matched, which is before the routes inside have matched anything. A `nest`
/// mounts the fallback under its prefix like any route.
pub fn router(state: RestState) -> Router {
    let routes = routes(state.clone());
    Router::new()
        .fallback_service(routes)
        .layer(axum::middleware::from_fn_with_state(
            state,
            domain_path::localize_domain_path,
        ))
        // Outside the routes, so a write whose client goes away finishes as
        // a whole, guard and all; see [`detach`].
        .layer(axum::middleware::from_fn(detach::detached_writes))
        // Outermost, so every answer carries its request id and every
        // failure is logged once with it; see [`request_id`]. The daemon
        // tags a request before it gets here, and then this does nothing.
        .layer(axum::middleware::from_fn(request_id::tag))
}

/// The routes [`router`] serves, guarded; see there.
fn routes(state: RestState) -> Router {
    Router::new()
        .route("/openapi.json", get(openapi_json))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        // The first-run path: public, CSRF-exempt by path like login, and 410
        // for good once any account exists. See [`auth::setup`].
        .route("/auth/setup", post(auth::setup))
        // Single sign-on: three public GETs, for the reason the four routes
        // above are public. The callback's protection is the single-use state
        // it generated and the cookie it bound to this browser, not a session
        // that does not exist yet. See [`oidc`].
        // One path, two verbs, and the difference is the whole security
        // story: the GET starts an ordinary sign-in and is public, the POST
        // starts a link and is an unsafe request by a signed-in account, so
        // the CSRF gate covers it and no other origin can start one.
        .route(oidc::LOGIN_PATH, get(oidc::login).post(oidc::start_link))
        .route(oidc::CALLBACK_PATH, get(oidc::callback))
        .route(oidc::PROVIDERS_PATH, get(oidc::providers))
        // Dynamic client registration, public by path for the reason the four
        // routes above are public: a client registers before anybody has
        // signed in anywhere, so there is no session it could carry. It is
        // NOT CSRF-exempt - a browser that happens to hold one still echoes
        // its token - and it is bounded four ways rather than by an identity
        // it cannot have. See [`oauth::register`].
        //
        // The body limit is its own, far below the mount's, and it is the
        // route's first bound rather than a refinement: axum resolves
        // extractors before a handler runs, so the burst limiter inside the
        // handler cannot decline to have buffered and parsed what arrived.
        // This can. The largest legal registration is ten 2048-character uris
        // beside a 100-character name, so 64 KiB is room to spare, and this is
        // the one write on the surface an anonymous caller can make.
        .route(
            oauth::REGISTER_PATH,
            post(oauth::register).route_layer(DefaultBodyLimit::max(oauth::MAX_REGISTER_BYTES)),
        )
        // The authorization endpoint, public by path for the reason
        // registration is: the browser a client sends here may have no session
        // yet, and Fluid carries it to the login page and back. Nothing is
        // granted by it - it answers a redirect to the consent screen, which
        // is where an account appears. See [`oauth::authorize`].
        .route(oauth::AUTHORIZE_PATH, get(oauth::authorize))
        // The consent pair, and NOT public: the whole point is that a person
        // decides, so both verbs need an account (any role), and the POST is
        // an unsafe request that the guard's CSRF rule covers like every
        // other.
        .route(
            oauth::AUTHORIZATIONS_PATH,
            get(oauth::authorization).post(oauth::decide),
        )
        // The token endpoint, public by path for the reason the two routes
        // above it are: the caller is a program that has never signed in here
        // and never will - what it takes away from this route is what it
        // authenticates with afterwards. It is NOT CSRF-exempt either, so a
        // page on another origin cannot drive an exchange from a signed-in
        // visitor's browser. Its own body limit, for the reason registration
        // has one: an anonymous caller decides how much of it arrives, and the
        // extractor has parsed the body before any rule in the handler runs.
        .route(
            oauth::TOKEN_PATH,
            post(oauth::token).route_layer(DefaultBodyLimit::max(oauth::MAX_TOKEN_BYTES)),
        )
        // RFC 7009 revocation, public by path for the token route's reason:
        // the caller is a program holding a token, never a session. Its own
        // small body limit, for the same reason too.
        .route(
            oauth::REVOKE_PATH,
            post(oauth::revoke).route_layer(DefaultBodyLimit::max(oauth::MAX_TOKEN_BYTES)),
        )
        .route("/domains", get(domains::list).post(domains_admin::create))
        // Admin only, enforced in the handler like every other admin route
        // here. Registered before the domain sub-paths for readability only;
        // axum's router is order-independent.
        .route("/domains/{domain}", delete(domains_admin::remove))
        // An account and the domain's 404, then the engine's own rule (a
        // manager of the domain, its owner or an instance admin): see
        // [`domains_admin::rename`]. Refused on a read-only instance like
        // every other mutation here.
        .route("/domains/{domain}/rename", post(domains_admin::rename))
        // A rename the MANIFEST made, finished or kept: the same gates as
        // the rename itself.
        .route(
            "/domains/{domain}/rename/finish",
            post(domains_admin::finish_manifest_rename),
        )
        .route(
            "/domains/{domain}/rename/keep",
            post(domains_admin::keep_manifest_rename),
        )
        // Whether a domain is private, and the two directions are gated
        // differently. PRIVATIZING is admin only: it hands the domain to the
        // caller, so a shared domain would otherwise be seized by whoever
        // asked first. RE-SHARING is served to the domain's own OWNER as well
        // as to an admin - they already see everything in it. A manager does
        // neither: it invites people and changes their levels, and deciding
        // who holds a domain is not one domain's administration to settle.
        // The split is documented in full on
        // [`domains_admin::set_visibility`].
        .route(
            "/domains/{domain}/visibility",
            put(domains_admin::set_visibility),
        )
        // Whether the domain reviews changes before they land. The same gate
        // unregistering it goes through - an instance admin, or a private
        // domain's owner - because both decide something about the whole
        // domain rather than about one engram in it, and taking review mode
        // off ends every actor's unshared drafts. See
        // [`domains_admin::set_review_mode`].
        .route(
            "/domains/{domain}/review",
            put(domains_admin::set_review_mode),
        )
        // Who is drafting in the domain, for whoever holds it: the read half of
        // the same card. Gated with the switch above rather than with the
        // domain reads below it, because a count of somebody else's unshared
        // work is the coordination view of the person answerable for the
        // domain. A pure read, so a read-only instance serves it. See
        // [`domains_admin::drafts`].
        .route("/domains/{domain}/drafts", get(domains_admin::drafts))
        // Who may reach a private domain. The listing is open to anyone who
        // may see the domain at all (a viewer-level member sees who else is
        // here); inviting, re-levelling and evicting need `Manage`, with the
        // one exception that a member may always remove ITSELF; and handing
        // the domain on needs `Own`. Every one of them answers 404 for a
        // domain the caller may not see, exactly as an unregistered name
        // does. See [`members`].
        .route("/domains/{domain}/members", get(members::list))
        .route(
            "/domains/{domain}/members/{principal}",
            put(members::set_member).delete(members::remove_member),
        )
        .route("/domains/{domain}/owner", put(members::set_owner))
        // Who reaches one domain's Reflection beyond what engram access
        // gives: a per-domain Reflection collaborator, on any domain kept as
        // files. Listing and changing need `Manage`; a collaborator may always
        // take itself off. See [`members`].
        .route(
            "/domains/{domain}/reflection-collaborators",
            get(members::list_reflection_collaborators),
        )
        .route(
            "/domains/{domain}/reflection-collaborators/{account}",
            put(members::set_reflection_collaborator)
                .delete(members::remove_reflection_collaborator),
        )
        // When the loops last ran, for the pages that show it; read rights.
        .route("/domains/{domain}/automation", get(automation::read))
        // The texts the server kept when a room could not save. Rights are
        // decided per entry in the engine; see [`kept`].
        .route("/domains/{domain}/kept", get(kept::list))
        .route(
            "/domains/{domain}/kept/{id}",
            get(kept::read).delete(kept::remove),
        )
        .route("/domains/{domain}/kept/{id}/file", get(kept::download))
        // The GET is gated with the share verbs, a pure read that stays served
        // on a read-only instance; the POST is a pull that writes, and does
        // not, and it is open to an instance admin and a manager of the
        // domain.
        .route(
            "/domains/{domain}/sync",
            get(domains_admin::sync_status).post(domains_admin::sync_now),
        )
        // The instance-wide read behind the top bar's share action: one call
        // that says whether any team domain has something to share. A pure
        // read like the per-domain GET above, and served the same way on a
        // read-only instance.
        .route("/sync", get(domains_admin::sync_summary))
        // The change stream: a GET behind the guard like every read, so the
        // session cookie is the whole of its auth and the CSRF exemption
        // applies by method. Read-only instances serve it. See [`events`].
        .route("/events", get(events::stream_events))
        // The share half of the same card. The preview is a GET that pulls,
        // so it is refused on a read-only instance like the writes below it;
        // the two conflict routes are offline verbs and need no connection.
        .route(
            "/domains/{domain}/sync/changes",
            get(domains_admin::share_changes_preview),
        )
        .route(
            "/domains/{domain}/sync/share",
            post(domains_admin::share_now).get(domains_admin::share_status),
        )
        .route(
            "/domains/{domain}/sync/proposals/{number}/withdraw",
            post(domains_admin::withdraw_proposal),
        )
        .route(
            "/domains/{domain}/sync/conflicts/{id}",
            get(domains_admin::conflict_detail),
        )
        .route(
            "/domains/{domain}/sync/conflicts/{id}/resolve",
            post(domains_admin::resolve_conflict),
        )
        // The caller's own draft conflicts, which any account that may write
        // the domain settles: a draft is its author's, so the share role is
        // not asked. The reads need domain read alone and are served
        // read-only; the resolve is a write and is not.
        .route(
            "/domains/{domain}/drafts/conflicts",
            get(domains_admin::list_draft_conflicts),
        )
        .route(
            "/domains/{domain}/drafts/conflicts/{id}",
            get(domains_admin::get_draft_conflict),
        )
        .route(
            "/domains/{domain}/drafts/conflicts/{id}/resolve",
            post(domains_admin::resolve_draft_conflict),
        )
        // The offline change surface: the list and the detail need domain
        // read alone and never pull, so they are served read-only; the
        // discard writes the working tree and is not. The literal `discard`
        // segment is registered first so it wins over the catch-all.
        .route(
            "/domains/{domain}/changes",
            get(domains_admin::list_domain_changes),
        )
        .route(
            "/domains/{domain}/changes/discard",
            post(domains_admin::discard_domain_changes),
        )
        .route(
            "/domains/{domain}/changes/{*path}",
            get(domains_admin::get_domain_change),
        )
        // Admin only as well, and a pure read: the archive download is the
        // backup story of a read-only mirror, so it stays served there.
        .route("/domains/{domain}/archive", get(archive::download))
        // The upload half, and the exception to the line above: both are
        // writes (a preview is the first half of one), so both are admin-only
        // AND refused on a read-only instance.
        //
        // Their own body limit, and the only two routes that have one: an
        // archive is a whole domain rather than one document, so the general
        // ceiling would refuse an export this same instance produced. Layered
        // on the method router, which puts it INSIDE the router-wide limit
        // below, and axum reads the innermost - so nothing else moves. See
        // [`ARCHIVE_BODY_BYTES`].
        .route(
            "/domains/{domain}/archive/preview",
            post(archive::preview).layer(DefaultBodyLimit::max(ARCHIVE_BODY_BYTES)),
        )
        .route(
            "/domains/{domain}/archive/import",
            post(archive::import).layer(DefaultBodyLimit::max(ARCHIVE_BODY_BYTES)),
        )
        // The attachment surface, beside the archive because both move bytes
        // rather than knowledge. The listing is a plain read; the bytes route
        // is a wildcard, because an attachment path is a path and carries its
        // own slashes, and its wildcard is terminal like every other one here.
        // The PUT and DELETE are editor writes refused on a read-only
        // instance; the GET is a read and stays served there.
        .route("/domains/{domain}/attachments", get(files::list))
        .route(
            "/domains/{domain}/files/{*path}",
            get(files::read).put(files::write).delete(files::remove),
        )
        .route("/domains/{domain}/tree", get(domains::tree))
        // The PUT and the PATCH are a manager's: see `save_manifest` and
        // `set_domain_policies`.
        .route(
            "/domains/{domain}/manifest",
            get(domains::manifest)
                .put(domains::save_manifest)
                .patch(domains::set_domain_policies),
        )
        .route(
            "/domains/{domain}/engrams",
            get(engrams::list).post(engrams::create),
        )
        // A wildcard, not a segment: a permalink is a path, so an engram in a
        // subfolder carries the slashes with it.
        .route(
            "/domains/{domain}/engrams/{*permalink}",
            get(engrams::detail)
                .put(engrams::save)
                .delete(engrams::remove),
        )
        // What points at one engram: a read, so it sits beside the detail
        // route rather than among the actions below. The permalink rides last
        // because a wildcard is terminal - the same shape, for the same
        // reason, as the collab upgrade further down.
        .route(
            "/domains/{domain}/inbound/{*permalink}",
            get(engrams::inbound),
        )
        // The page rides in the query or the body: an engram's permalink or a
        // Reflection page's path, for the same three routes.
        .route("/domains/{domain}/history", get(history::list))
        .route("/domains/{domain}/history/version", get(history::version))
        .route("/domains/{domain}/history/restore", post(history::restore))
        // Actions rather than sub-paths of `/engrams/{*permalink}`, whose
        // wildcard cannot be followed by another segment: the permalink of
        // the engram being retired or moved rides in the body instead.
        // The collab upgrade: a GET, so the guard's CSRF exemption applies by
        // method; role, read_only and Origin are enforced in the handler,
        // before upgrade. The wildcard is terminal, so nested permalinks ride
        // the path exactly as the engram detail route takes them.
        .route(
            "/collab/{domain}/{*permalink}",
            get(crate::collab::ws::join),
        )
        // The reflection room: the same protocol, the Reflection's edit
        // right, enforced in the handler before upgrade.
        .route(
            "/collab-reflection/{domain}/{*path}",
            get(crate::collab::ws::join_reflection),
        )
        .route("/domains/{domain}/retire", post(engrams::retire))
        .route("/domains/{domain}/move", post(engrams::move_action))
        // Not domain-scoped like the routes above it: the document being
        // validated may not exist yet, so there is no path segment to name a
        // domain with. It lives here rather than beside `/search` and its
        // siblings because what it checks is engram markdown.
        .route("/validate", post(engrams::validate))
        .route("/search", get(discovery::search))
        .route("/vocabulary", get(discovery::vocabulary))
        .route("/context", get(discovery::context))
        .route("/activity", get(discovery::activity))
        .route("/graph", get(graph::graph))
        // The consolidation queue, read-only: detection runs, nothing is
        // recorded, so opening the maintenance page never counts as the sweep
        // it is asking about. See [`evolve::queue`].
        .route("/evolve", get(evolve::queue))
        // The acknowledgment pair, editor-only and CSRF-guarded like every
        // other mutation here. Domain-scoped in the path, engram in the body:
        // a permalink is a path of its own, so it cannot ride a segment before
        // an action name.
        .route(
            "/domains/{domain}/evolve/ack",
            post(evolve::acknowledge).delete(evolve::unacknowledge),
        )
        // The Reflection: a domain's documents for people. Rights are the
        // Reflection's own, decided in the engine; see `reflections`.
        .route("/reflection/domains", get(reflections::domains))
        .route("/reflection/missed", get(reflection_pages::missed))
        .route("/domains/{domain}/reflection", get(reflections::status))
        .route("/domains/{domain}/reflection/tree", get(reflections::tree))
        // The end of a waiting restore: an instance admin or a manager.
        .route(
            "/domains/{domain}/reflection/restore/skip",
            post(domains_admin::skip_reflection_restore),
        )
        // This server as the new home of a Reflection: an instance admin
        // only, on every route.
        .route(
            "/domains/{domain}/reflection/takeover",
            get(reflection_takeover::status)
                .post(reflection_takeover::start)
                .delete(reflection_takeover::cancel),
        )
        .route(
            "/domains/{domain}/reflection/takeover/resolve",
            post(reflection_takeover::resolve),
        )
        .route("/reflection/takeovers", get(reflection_takeover::list))
        // The same for the evolve home alone.
        .route(
            "/domains/{domain}/evolve-home/move",
            get(evolve_home_move::status)
                .post(evolve_home_move::start)
                .delete(evolve_home_move::cancel),
        )
        .route("/evolve-home/moves", get(evolve_home_move::list))
        .route(
            "/domains/{domain}/reflection/move",
            post(reflections::move_to),
        )
        .route(
            "/domains/{domain}/reflection/disclose",
            post(reflections::disclose),
        )
        // A page's settings, retirement and clock: static routes with the
        // page in the body or the query, since nothing may follow the
        // page wildcard.
        .route(
            "/domains/{domain}/reflection/settings",
            patch(reflection_pages::settings),
        )
        .route(
            "/domains/{domain}/reflection/retire",
            post(reflection_pages::retire),
        )
        .route(
            "/domains/{domain}/reflection/restore",
            post(reflection_pages::restore),
        )
        .route(
            "/domains/{domain}/reflection/mark-stale",
            post(reflection_pages::mark_stale),
        )
        .route(
            "/domains/{domain}/reflection/clock",
            get(reflection_pages::clock),
        )
        .route(
            "/domains/{domain}/reflection/threads",
            get(reflections::threads).post(reflections::open),
        )
        .route(
            "/domains/{domain}/reflection/threads/{id}/{action}",
            post(reflections::step),
        )
        .route(
            "/domains/{domain}/reflection/queue",
            get(reflections::queue),
        )
        .route(
            "/domains/{domain}/reflection/review",
            get(reflections::review),
        )
        .route(
            "/domains/{domain}/reflection/summary",
            get(reflections::summary),
        )
        .route(
            "/domains/{domain}/reflection/search",
            get(reflections::search),
        )
        .route(
            "/domains/{domain}/reflections/{*path}",
            get(reflections::read)
                .put(reflections::save)
                .delete(reflections::remove),
        )
        // A Reflection's files: a static listing, a wildcard for the bytes
        // and a static move, so the move never competes with the wildcard.
        // Rights are the Reflection's own, decided in the engine.
        .route(
            "/domains/{domain}/reflection/assets",
            get(reflections::assets),
        )
        .route(
            "/domains/{domain}/reflection/assets/{*path}",
            get(reflections::asset_read)
                .put(reflections::asset_write)
                .delete(reflections::asset_remove),
        )
        .route(
            "/domains/{domain}/reflection/move-asset",
            post(reflections::asset_move),
        )
        // Admin only, enforced inside the handlers: the guard below stops at
        // viewer. See [`users_api`] for the three rules these first mutating
        // routes are held to.
        .route("/users", get(users_api::list).post(users_api::create))
        .route("/users/bulk", post(users_api::bulk))
        .route("/accounts/search", get(account_search::search))
        .route(
            "/users/{name}",
            get(users_api::get_one)
                .patch(users_api::update)
                .delete(users_api::remove),
        )
        .route("/users/{name}/drafts", delete(users_api::discard_drafts))
        .route(
            "/users/{name}/writes",
            get(users_api::get_writes).put(users_api::set_writes),
        )
        // Admin only, inside the handlers, like the users routes; see
        // [`agents_api`].
        .route("/agents", get(agents_api::list).post(agents_api::create))
        .route("/agents/{name}", delete(agents_api::remove))
        .route("/agents/{name}/tokens", post(agents_api::issue_token))
        .route(
            "/agents/{name}/tokens/{id}",
            delete(agents_api::revoke_token),
        )
        // Rights decided inside the handlers: admins, and private domains'
        // owners and managers where the instance allows it; see
        // [`invites_api`].
        .route("/invites", get(invites_api::list).post(invites_api::create))
        .route("/invites/{id}", delete(invites_api::revoke))
        .route(invite_redeem::CONFIRM_PATH, post(invite_redeem::confirm))
        .route(invite_redeem::REDEEM_PATH, post(invite_redeem::redeem))
        .route("/users/{name}/password", post(users_api::reset_password))
        // Admin only, inside the handler: frees a GitHub account linked to
        // the wrong Crystalline account. See [`github_link`].
        .route(
            "/users/{name}/github-link",
            delete(users_api::unlink_github),
        )
        // Admin only as well, and enforced the same way. The GET is a pure
        // read and is served on a read-only instance; the three mutations
        // are refused there, like every other write on this surface.
        .route(
            "/settings/github",
            get(github_settings::status).delete(github_settings::disconnect),
        )
        // Admin only too, and a pure read: who may use the domains connected
        // through the GitHub App cannot be learned from GitHub right now, or
        // which of them are closed. The admin banner reads it on every page,
        // so it is its own route rather than `GET /settings/github`, whose
        // read consumes a device flow's failure.
        .route("/github/access", get(github_settings::access))
        .route("/settings/github/connect", post(github_settings::connect))
        .route("/settings/github/token", post(github_settings::token))
        // Creating the instance's GitHub App through GitHub's manifest flow:
        // the form is admin only under the CSRF check; the two landings are
        // where GitHub sends the browser back, public by path so a lost
        // session gets a page rather than a raw 401. The created landing
        // checks the admin and the session the form was handed to itself.
        // See [`github_app_create`].
        .route(
            "/settings/github/app/manifest",
            post(github_app_create::manifest),
        )
        .route(
            github_app_create::CREATED_PATH,
            get(github_app_create::created),
        )
        .route(github_app_create::SETUP_PATH, get(github_app_create::setup))
        // The same admin gate a team-domain create answers to, and a pure
        // read: a peek at a repository's MANIFEST that never registers
        // anything. See [`domains_admin::github_domain_name`].
        .route(
            "/github/domain-name",
            get(domains_admin::github_domain_name),
        )
        // The self-service half of the same surface, and the one settings
        // path that is not admin-only: an account's OWN GitHub identity, the
        // credential its shares go out on when this instance shares
        // personally. No name in the path - the session already names the
        // account - so a caller can only ever manage their own. The GET is a
        // pure read and stays served on a read-only instance; the three
        // mutations are refused there like every other write here.
        .route(
            "/me/github-identity",
            get(github_identity::status).delete(github_identity::disconnect),
        )
        .route(
            "/me/github-identity/connect",
            post(github_identity::connect),
        )
        .route("/me/github-identity/token", put(github_identity::token))
        // The same person's link through the GitHub App, made with the App's
        // web flow. Open to every signed-in account, viewers included: the
        // link says who the person is at GitHub. The callback is where GitHub
        // sends the browser back; it is NOT a public path, because the
        // session that started the link is what it is bound to. See
        // [`github_link`].
        .route(
            "/me/github-link",
            get(github_link::status).delete(github_link::unlink),
        )
        .route("/me/github-link/start", post(github_link::start))
        .route(github_link::CALLBACK_PATH, get(github_link::callback))
        .route(github_link::GO_PATH, get(github_link::go))
        // The GitHub App's webhook, public by path: GitHub has no session
        // and no CSRF token, and the guard hands it to the handler without
        // looking for either. The proof is the signature over the body. The
        // handler takes the raw body and reads it only once a secret is
        // configured and a well-formed signature header is there, up to its
        // own limit (larger than the mount's: GitHub sends deliveries of up
        // to 25 MB), and checks the signature before it parses anything.
        // See [`github_webhook`].
        .route(github_webhook::PATH, post(github_webhook::receive))
        // The other half of the same self-service idea: the tokens this
        // account's AGENTS authenticate with when `auth.mcp` is on. Open to
        // every signed-in account, viewers included - an agent acts as the
        // account that issued its token, so a viewer's agent is read-only by
        // construction - and to no anonymous caller, which has no account to
        // issue for. No name in the path, for the reason the identity routes
        // above carry none: the session already names the account, so a
        // caller can only ever reach its own. All four are served on a
        // read-only instance, which is this surface's one departure from the
        // rule that read-only refuses every unsafe method: that setting
        // protects the knowledge, a token is account state in the accounts
        // database rather than knowledge, and a read-only team server with
        // `auth.mcp` on is exactly where an agent cannot connect at all
        // without one.
        .route(
            "/me/mcp-tokens",
            get(mcp_tokens::list).post(mcp_tokens::issue),
        )
        // The caller's own display name, the one field of an account a person
        // may change about themselves: no name in the path for the reason the
        // routes above carry none. Refused on a read-only instance, like the
        // admin route that writes the same column. See [`users_api::update_me`].
        .route("/me", patch(users_api::update_me))
        .route("/me/mcp-tokens/{id}/rotate", post(mcp_tokens::rotate))
        .route("/me/mcp-tokens/{id}", delete(mcp_tokens::revoke))
        // The caller's own OAuth grants - the clients connected through
        // `/oauth/authorize` - on the exact settlement the token routes above
        // carry: self-service, every account included, served on a
        // read-only instance because a grant is account state rather than
        // knowledge. Revoking deletes the row outright, so both of its
        // tokens stop resolving at the MCP gate on the very next request.
        .route("/me/oauth-grants", get(oauth_grants::list))
        .route("/me/oauth-grants/{id}", delete(oauth_grants::revoke))
        // The caller's own single sign-on identities, on the same settlement
        // as the tokens above: self-service, every account included, and
        // served on a read-only instance because a link is account state
        // rather than knowledge. Making one is not here - that is the sign-on
        // itself, which is the only thing that can prove the identity is the
        // caller's.
        .route("/me/identity-links", get(identity_links::list))
        .route(
            "/me/identity-links/{issuer}",
            delete(identity_links::unlink),
        )
        // Share-links on a draft: the one seam through which a person sees,
        // and then edits, a page somebody else has not shared with the team
        // yet. The minting and listing halves are domain-addressed and
        // author-only; redeeming, joining and leaving carry no domain in the
        // path, because the link itself names the draft and asking the caller
        // to repeat it would only make a second thing that could disagree.
        // Every one of them is served on a read-only instance, on the
        // settlement the token routes above carry: a grant is account state in
        // the accounts database and a join is a record in this process's
        // memory, and neither is knowledge. The write they enable is refused
        // by read-only in the engine, exactly as it always was.
        .route(
            "/domains/{domain}/draft-links",
            get(draft_links::list).post(draft_links::mint),
        )
        .route("/draft-links/{id}", delete(draft_links::revoke))
        .route("/draft-links/accept", post(draft_links::accept))
        .route("/draft-links/join", post(draft_links::join))
        .route("/draft-links/leave", post(draft_links::leave))
        .fallback(unknown_path)
        // Applies to every method router registered above it, so it stays
        // below the routes and above the guard.
        .method_not_allowed_fallback(wrong_method)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::guard,
        ))
        // Outermost, so an oversized body is refused before the guard reads a
        // cookie or the store is touched. See [`MAX_BODY_BYTES`].
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

/// `GET /openapi.json` - this API's own OpenAPI 3.1 document.
///
/// Served *behind* the viewer guard, with no [`auth`] `PUBLIC_PATHS` exception:
/// the description of a closed API is part of what being closed by default
/// protects, and an unauthenticated caller learning every path and parameter
/// would undo what the guard's answering 401 ahead of routing is for. Nothing
/// is lost by that. The document is a committed artifact at
/// `crates/service/openapi/fluid-v1.json`, and the UI's client generator reads
/// the file rather than this route, so tooling never needs a running server -
/// let alone an unauthenticated one.
#[utoipa::path(
    get,
    path = "/api/v1/openapi.json",
    tag = "meta",
    operation_id = "get_openapi_document",
    summary = "This API's own OpenAPI 3.1 document.",
    description = "Served behind the viewer guard like every other data route: \
                   the description of a closed API is part of what being closed \
                   by default protects. Tooling does not need this route, since \
                   the document is a committed artifact in the repository at \
                   `crates/service/openapi/fluid-v1.json`.",
    responses(
        (
            status = 200,
            description = "This document. Behind the viewer guard like every \
                           other data route.",
            body = Object,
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
async fn openapi_json() -> axum::Json<utoipa::openapi::OpenApi> {
    axum::Json(openapi_document())
}

/// Answer an unknown `/api/v1` path in problem+json rather than letting it
/// fall through to the MCP transport, which would reply in its own shape.
async fn unknown_path() -> ApiError {
    ApiError::not_found("unknown API path")
}

/// Answer a known path asked for with a method it does not serve, in
/// problem+json rather than axum's empty 405.
async fn wrong_method() -> ApiError {
    ApiError::method_not_allowed()
}

/// Refuse a mutation on a read-only instance, ahead of every check that reads
/// the config, a credential or the domain's content.
///
/// The one thing that may run before it is the domain gate below, and on four
/// routes it does ([`files::write`], [`files::remove`] and the two evolve
/// acknowledgments): a domain the caller may not see must answer the 404 an
/// unregistered name answers, on a read-only instance exactly as on a writable
/// one, and it cannot do that from behind a 403 that names the instance's
/// mode. It costs two membership reads on a request that was going to be
/// refused; it buys an answer that does not vary with a setting the caller can
/// observe. The routes that kept the old order are the ones where both checks
/// answer 403 anyway, so nothing there is worth reordering.
///
/// One spelling for every admin module rather than one per module, so a
/// read-only instance answers the same way whichever settings surface was
/// asked. The `crystalline` CLI on the server that holds the data is the
/// recovery path - there is no flag that reopens this surface, on purpose
/// (resolved ambiguity 7 in the plan).
/// Who may read a domain just changed (visibility, a membership, an
/// account's role, Reflection level or state): look, off the request, for
/// Reflection pages that now cite a domain fewer people may read and
/// schedule their backup, so they drop off the backup branch at once
/// instead of at the next edit (`Engine::schedule_too_wide_backups`).
pub(crate) fn readers_changed(state: &RestState) {
    let engine = state.engine.clone();
    tokio::spawn(async move {
        engine.schedule_too_wide_backups().await;
    });
}

pub(crate) fn refuse_read_only(state: &RestState) -> Result<(), ApiError> {
    if state.engine.read_only() {
        return Err(ApiError::forbidden(READ_ONLY_INSTANCE));
    }
    Ok(())
}

/// The one sentence a read-only instance refuses a write with on this
/// surface: from [`refuse_read_only`] on every route that asks it, and from
/// the engine's own read-only error, which the problem mapping rewords.
pub(crate) const READ_ONLY_INSTANCE: &str = "this instance is read-only; changes are disabled here - \
                                             use the `crystalline` CLI on the server that holds the data";

/// Refuse a request that names a domain this caller may not see, in the words
/// a domain nobody registered is refused with.
///
/// The equality is the point, so it is one call rather than two messages kept
/// in step: `Engine::require_domain` raises its `UnknownDomain` for a hidden
/// name and for an unregistered one alike, and the registered set that error
/// lists already has the caller's hidden domains taken out of it. A hidden
/// domain therefore answers 404 and never 403 - being told "forbidden" would
/// confirm the existence the privacy is for.
///
/// Every domain-addressed route whose engine verb is not itself scoped opens
/// with this: the MANIFEST read, the attachment listing and bytes, the inbound
/// list's siblings. A resolver that cannot answer propagates as a 500 through
/// the engine's `EngineError::Internal`, so this fails closed.
pub(crate) async fn require_domain_read(
    state: &RestState,
    identity: &Identity,
    domain: &str,
) -> Result<(), ApiError> {
    state
        .engine
        .require_domain(domain, &identity.scope())
        .await?;
    Ok(())
}

/// Refuse with the write list's sentence when the caller's write list is
/// what keeps it from a step on `domain`.
///
/// `needed` is `None` for the write question
/// ([`crate::scope::DomainAccess::write_list_excludes`]) and `Some(Own)` or
/// `Some(Manage)` for an owner or manager step, where the list is named only
/// when the caller would hold `needed` without it
/// ([`crate::scope::DomainAccess::write_list_refuses`]).
///
/// The cap itself is in the rights resolver, so every gate that reads
/// `right` or `write_right` already refuses; this is the sentence for those
/// gates, and the whole gate for the admin-only routes that read neither
/// (privatizing, the archive import). A resolver that cannot answer
/// refuses, never a fallback.
pub(crate) async fn refuse_off_write_list(
    state: &RestState,
    identity: &Identity,
    domain: &str,
    needed: Option<DomainRight>,
) -> Result<(), ApiError> {
    let scope = identity.scope();
    let answer = match needed {
        None => state.access.write_list_excludes(&scope, domain).await,
        Some(needed) => {
            state
                .access
                .write_list_refuses(&scope, domain, needed)
                .await
        }
    };
    let excluded = answer
        .map_err(|e| ApiError::hidden(format!("this domain's membership is unreadable: {e:#}")))?;
    if let Some(account) = excluded {
        return Err(ApiError::forbidden(
            crate::engine::WriteBlock::WriteList { account }.sentence(domain),
        ));
    }
    Ok(())
}

/// Why an account with no GitHub link may not change a domain GitHub governs: a
/// person reads this, so it names the fix without a command line or a setting.
pub(crate) const LINK_GITHUB_TO_WRITE: &str = "You have not linked your GitHub account yet. GitHub decides who may change this domain, so link yours in your profile, under GitHub identity.";

/// The caller, when the request may mutate content in `domain`.
///
/// Three refusals in the order they have to happen:
///
/// 1. a domain this caller may not see is the 404 above, decided before
///    anything else, so a stranger writing to a private domain learns exactly
///    what a stranger writing to a domain nobody registered learns;
/// 2. then the instance role, unchanged: a domain invitation widens what an
///    account may *reach*, never what its instance role lets it *do*, so a
///    domain editor who is an instance viewer is still refused here. On a
///    domain GitHub governs only a signed-in account is required instead,
///    because there the GitHub role decides and the instance role does not
///    cap it (an instance viewer with GitHub write writes); step 3 refuses
///    everybody else, instance `none` included;
/// 3. then the capped right (`DomainAccess::write_right`), which carries the
///    membership level, what a private domain adds, and the write list. A
///    caller off the write list is refused with the sentence that names the
///    list (`refuse_off_write_list`); otherwise the message names the level
///    the caller holds, because "forbidden" on a domain they can see and read
///    is otherwise indistinguishable from a bug.
///
/// Off a governed domain, step 3 can only fire on a private domain. On a
/// shared one the right is the instance role's own (the policy in
/// `crate::scope`), so a caller past step 2 holds `Write` or better by
/// construction.
///
/// Privatizing a domain and the archive import are `require_admin` and carry
/// no membership gate, since an admin resolves to [`DomainRight::Own`]
/// everywhere; the write list narrows that, so each of them calls
/// `refuse_off_write_list`. The origin pull is a pull and is not affected.
///
/// Saving a domain's MANIFEST, setting its policies and renaming it are not
/// gated here either: they need the domain right Manage, read uncapped by
/// the instance role, which is the engine's gate. So an instance viewer who
/// manages a private domain does those, and this gate would refuse them.
/// The engram routes that save, create over or delete the MANIFEST ask
/// [`require_domain_write_at`], which lets that manager through as well; a
/// move keeps this gate.
///
/// `DELETE /domains/{domain}` used to be the third. It is not admin-only any
/// more: it runs `Identity::require_account` and hands the decision to
/// `Engine::unregister_domain`, whose `require_domain_owner` is owner-or-admin
/// and is the same rule the MCP verb and the CLI remove through. So its gate is
/// the engine's rather than absent. The share surfaces beside them are NOT in that set: their gate
/// moves with `github.share_identity`, so an instance editor reaches them in
/// personal mode, and they carry a domain gate of their own.
pub(crate) async fn require_domain_write(
    state: &RestState,
    identity: &Identity,
    domain: &str,
) -> Result<Caller, ApiError> {
    require_domain_write_for(state, identity, domain, None)
        .await
        .map(|(caller, _)| caller)
}

/// [`require_domain_write`] for a write of `target`: the MANIFEST is also
/// its manager's. A caller refused for the instance role or the membership
/// still edits, captures over or deletes `domain`'s own MANIFEST when they
/// may save it whole ([`crate::engine::Engine::writes_manifest_as_manager`]:
/// a manager of the domain, its owner or an instance admin, read uncapped by
/// the instance role), as the MANIFEST save and MCP let them. A move never
/// comes here. The other refusals stand: the not-found, the sign-in, the
/// write list and the GitHub link of a governed domain. The engine still
/// asks the policy keys, the admin keys and the reset rule.
///
/// The `bool` says the fallback let the caller through; the route then runs
/// the verb inside `crystalline_engine::manager_write::admitted`, so the
/// verb holds it to the MANIFEST it resolves itself.
pub(crate) async fn require_domain_write_at(
    state: &RestState,
    identity: &Identity,
    domain: &str,
    target: crate::engine::ManifestTarget<'_>,
) -> Result<(Caller, bool), ApiError> {
    require_domain_write_for(state, identity, domain, Some(target)).await
}

/// The gate both answer through; `manifest` is the target that may lift the
/// instance role's and the membership's refusal.
async fn require_domain_write_for(
    state: &RestState,
    identity: &Identity,
    domain: &str,
    manifest: Option<crate::engine::ManifestTarget<'_>>,
) -> Result<(Caller, bool), ApiError> {
    let scope = identity.scope();
    state.engine.require_domain(domain, &scope).await?;
    // Whether this caller writes `manifest` as the domain's manager, asked
    // only once a refusal it could lift is in hand.
    let manager = || async {
        match manifest {
            Some(target) => {
                state
                    .engine
                    .writes_manifest_as_manager(domain, target, &scope)
                    .await
            }
            None => false,
        }
    };
    // A signed-in account is still required on a governed domain, so the
    // anonymous visitor gets the 401 every other write gives it.
    let caller = if state.access.governs(domain) {
        Caller::Account(identity.require_account()?)
    } else {
        match identity.require_editor() {
            Ok(caller) => caller,
            // The instance role's refusal is the one a manager of the
            // domain passes for its MANIFEST.
            Err(refused) if refused.status == axum::http::StatusCode::FORBIDDEN => {
                return match identity.require_account() {
                    Ok(user) if manager().await => Ok((Caller::Account(user), true)),
                    _ => Err(refused),
                };
            }
            Err(refused) => return Err(refused),
        }
    };
    // The capped right rather than the bare domain answer, so this gate and the
    // MCP one are one rule with one spelling (`DomainAccess::write_right`). It
    // carries the write list too, so the list is asked again only to word a
    // refusal.
    let right = state
        .access
        .write_right(&scope, domain)
        .await
        // Never a fallback: a write that cannot learn what its caller may do
        // refuses rather than proceeding on an assumption.
        .map_err(|e| ApiError::hidden(format!("this domain's membership is unreadable: {e:#}")))?;
    if right < DomainRight::Write {
        refuse_off_write_list(state, identity, domain, None).await?;
        if let Caller::Account(user) = &caller
            && state.access.governs(domain)
            && matches!(state.access.github_link_of(&user.name).await, Ok(None))
        {
            // A link cannot help while the App itself cannot be used, so the
            // person is told that, in words that fit who reads them.
            if let Err(refusal) = state.engine.github_link_app_explained()
                && let Some(reason) = refusal.reason
            {
                return Err(ApiError::forbidden(reason.plain_sentence()));
            }
            return Err(ApiError::forbidden(LINK_GITHUB_TO_WRITE));
        }
        // The membership's refusal, which a manager passes for its MANIFEST.
        if manager().await {
            return Ok((caller, true));
        }
        return Err(ApiError::forbidden(format!(
            "your membership on this domain is {}, and editor access is required",
            member_level_word(right)
        )));
    }
    Ok((caller, false))
}

pub(crate) use crate::scope::member_level_word;

/// Refuse a new password shorter than
/// [`crystalline_identity::auth_store::MIN_PASSWORD_CHARS`] before it is
/// hashed. The store would accept it; `crystalline users` refuses it too, and
/// both answer with the same sentence. Only a password being chosen is
/// checked: a shorter one set before the rule existed keeps signing in.
///
/// Here rather than in [`users_api`], which is where it started, because the
/// first-run [`auth::setup`] creates an account too and a second spelling of
/// the same rule is how the two surfaces would drift: an installation whose
/// very first admin was allowed a password no later account could have is
/// exactly the wrong place to discover that.
pub(crate) fn check_password(password: &str) -> Result<(), ApiError> {
    match crystalline_identity::auth_store::new_password_problem(password) {
        Some(problem) => Err(ApiError::unprocessable(problem)),
        None => Ok(()),
    }
}

/// Split a comma-separated query parameter into the `Vec<String>` the engine's
/// params take, dropping the whitespace and the empties a hand-written URL
/// brings with it: `?tags=a,%20b,` asks for `a` and `b` rather than for a tag
/// that is one space long, and an absent parameter asks for nothing at all.
///
/// Every list-valued parameter on this surface arrives this way rather than as a
/// repeated key: one spelling for a caller to learn, and the same one the engine
/// then sees whichever endpoint it came through.
fn csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A [`RestState`] over an empty in-memory engine and a fresh auth
    /// database: enough to exercise the state's own machinery without a domain
    /// on disk behind it.
    async fn test_state() -> (tempfile::TempDir, RestState) {
        let dir = tempfile::tempdir().unwrap();
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            crystalline_core::config::GlobalConfig::default(),
            None,
            None,
        ));
        let auth = Arc::new(
            AuthStore::open(&dir.path().join("web-auth.db"))
                .await
                .unwrap(),
        );
        (dir, RestState::new(engine, auth, &[]).unwrap())
    }

    /// The cap the admin routes borrow: whatever calls
    /// [`RestState::with_login_slot`] - a login, an account being created, a
    /// password being reset - only [`LOGIN_SLOTS`] of them hold argon2's
    /// working memory at a time. Asserted on the mechanism, by counting how
    /// many bodies are inside at once, rather than on how long anything took.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_login_limiter_caps_every_caller_that_hashes() {
        let (_dir, state) = test_state().await;
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut tasks = Vec::new();
        for _ in 0..32 {
            let (state, live, peak) = (state.clone(), live.clone(), peak.clone());
            tasks.push(tokio::spawn(async move {
                state
                    .with_login_slot(async {
                        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        live.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await
                    .unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(live.load(Ordering::SeqCst), 0, "every permit came back");
        let peak = peak.load(Ordering::SeqCst);
        assert!(
            peak <= LOGIN_SLOTS,
            "at most {LOGIN_SLOTS} may hash at once, saw {peak}"
        );
        assert!(peak > 1, "and the limiter must not serialize them either");
    }

    /// How many times a request through the whole router resolved its
    /// caller, and the status it was answered with.
    async fn resolves_for(state: &RestState, path: &str) -> (usize, http::StatusCode) {
        use tower_service::Service;
        let request = axum::http::Request::builder()
            .uri(path)
            .body(axum::body::Body::empty())
            .unwrap();
        auth::RESOLVE_COUNT
            .scope(std::cell::Cell::new(0), async {
                let status = router(state.clone()).call(request).await.unwrap().status();
                (auth::RESOLVE_COUNT.with(|count| count.get()), status)
            })
            .await
    }

    /// A request resolves its caller once, also when its path names a domain
    /// by an alias, where the step ahead of routing has to know the caller
    /// to decide whether to spell the local name: the guard takes that
    /// answer, the refusal of a caller nobody signed in included.
    #[tokio::test]
    async fn a_request_resolves_its_caller_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("platform");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = crystalline_core::config::GlobalConfig::default();
        config.domains.insert(
            "platform".to_string(),
            crystalline_core::config::DomainEntry {
                path: Some(root),
                aliases: vec!["eng".to_string()],
                ..Default::default()
            },
        );
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Arc::new(Engine::new(
            Arc::new(crystalline_index::StoreLock::new(store)),
            config,
            None,
            None,
        ));
        let auth = Arc::new(
            AuthStore::open(&dir.path().join("web-auth.db"))
                .await
                .unwrap(),
        );
        let state = RestState::new(engine, auth, &[]).unwrap();
        assert_eq!(
            state.engine.local_domain_name("eng").await.as_deref(),
            Some("platform"),
            "the alias is what the step ahead of routing rewrites"
        );

        for path in ["/domains/eng/tree", "/domains/platform/tree", "/search"] {
            let (resolves, status) = resolves_for(&state, path).await;
            assert_eq!(resolves, 1, "{path}");
            assert_eq!(status, http::StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[test]
    fn a_comma_list_splits_and_drops_the_empties() {
        assert_eq!(csv(Some("a,b")), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(
            csv(Some(" a , b ")),
            vec!["a".to_string(), "b".to_string()],
            "a hand-written list is not punished for its spaces"
        );
        assert_eq!(csv(Some("a,,")), vec!["a".to_string()]);
        assert!(
            csv(Some("")).is_empty(),
            "no values rather than one empty one"
        );
        assert!(csv(Some(" , ")).is_empty());
        assert!(csv(None).is_empty(), "an absent parameter asks for nothing");
    }
}
