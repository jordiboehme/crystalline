//! Who a REST request is, and what that lets it do.
//!
//! Four ways in, tried in this order and never blended:
//!
//! 1. **The trusted header.** An upstream proxy has already authenticated the
//!    caller and names them in the header `auth.trusted_header` configures. The
//!    account is provisioned at viewer on first sight, so an SSO deployment
//!    needs no separate user creation step. Believed only when configured: an
//!    instance that has not been told to trust a proxy ignores the header
//!    whatever a client sends.
//! 2. **The forward-auth headers.** With `auth.proxy_headers` on, a proxy that
//!    speaks the standard `Remote-*` quartet is believed the same way, and the
//!    identity it asserts is keyed as `(proxy, <the forwarded user>)` in the
//!    identity-link table - the same durable key single sign-on uses, so a
//!    header identity and a provider identity are two people until somebody
//!    links them. Off by default and trust-the-proxy by construction: safe
//!    only where this instance is unreachable except through that proxy and
//!    the proxy strips client-supplied copies of the headers. The two header
//!    modes are mutually exclusive and refused together at startup.
//! 3. **The session cookie.** [`SESSION_COOKIE`] carries a token issued by
//!    `POST /auth/login`; the store resolves it to an account and the session's
//!    CSRF token.
//! 4. **Anonymous.** With `auth.anonymous` on, a request that carries none of
//!    them is still served, at viewer level and with no account behind it.
//!
//! Every one of those settings is resolved once, when the HTTP surface is
//! built (see [`AuthCfg`]), matching `service.read_only`: a flip takes effect
//! at the next start, never halfway through a served request.
//!
//! Everything below the auth endpoints is closed by default. [`guard`] runs
//! ahead of routing for every `/api/v1` path, so a caller with no identity is
//! told to authenticate rather than being told which paths exist, and a route
//! added later is guarded the moment it is registered rather than when someone
//! remembers to add an extractor to it.

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, header};
use axum::middleware::Next;
use axum::response::Response;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use crystalline_core::config::{GlobalConfig, ShareIdentityMode};
use crystalline_identity::usage::Door;
use tokio::sync::Semaphore;

use super::auth_store::{
    AuthStore, DEFAULT_OIDC_ROLE, PasswordCheck, RefusalKind, Role, SessionMint, StoreRefusal,
    User, dummy_verify, normalize_account_name,
};
use super::login_throttle::Verdict;
use super::oidc::sanitize_account_name;
use super::{ApiError, ApiJson, ProblemDetail, RestState};
use crate::scope::Scope;

/// The session cookie. Named for the UI it serves so it never collides with a
/// cookie another app sets on a shared host.
pub const SESSION_COOKIE: &str = "fluid_session";

/// The header a mutating request echoes its session's CSRF token in.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// How long a session stays valid. Long enough that a browser kept open across
/// a holiday is still logged in, short enough that an abandoned cookie expires
/// within a quarter. Logging out revokes immediately either way.
pub const SESSION_TTL_SECS: i64 = 30 * 24 * 60 * 60;

/// How many password verifications may run at once. Argon2id at
/// `PASSWORD_PARAMS` costs 64 MiB per verification, and every one runs
/// on a `spawn_blocking` thread, of which tokio allows 512: unbounded, a burst
/// of logins would reserve gigabytes of memory before any of them finished.
/// Four is enough that a household of users never queues noticeably and small
/// enough that the worst case is a rounding error.
pub const LOGIN_SLOTS: usize = 4;

/// The header a forward-auth proxy names the authenticated person in, and the
/// three beside it that say how to show them and what they belong to.
///
/// A fixed set rather than four configurable names: `Remote-User` and its
/// siblings are what a forward-auth proxy already sends, and a deployment
/// whose proxy sends something else has `auth.trusted_header` for the name it
/// does send. Lowercase, which is how a header map compares.
const REMOTE_USER_HEADER: &str = "remote-user";
const REMOTE_NAME_HEADER: &str = "remote-name";
const REMOTE_EMAIL_HEADER: &str = "remote-email";
const REMOTE_GROUPS_HEADER: &str = "remote-groups";

/// The issuer half of a forward-auth identity's durable key.
///
/// There is no issuer url in this mode - a proxy is not an OpenID Connect
/// provider - so every header identity is namespaced under this one value and
/// keyed as `(proxy, <the forwarded user>)` in the identity-link table. That
/// makes a header-provisioned account and a provider-provisioned account for
/// the same person two accounts until an admin links them, which is the
/// no-silent-linking rule applied to a mode that asserts nothing but a name.
///
/// A constant rather than a setting: one instance sits behind one proxy, and
/// an operator who ever needs to tell two apart has an additive key to ask
/// for rather than a stored value to keep in step with their proxy.
pub const PROXY_ISSUER: &str = "proxy";

/// The one path the CSRF check cannot apply to: there is no session yet, so
/// there is no token to echo.
const LOGIN_PATH: &str = "/auth/login";

/// The first-run path, which is pre-session for the same reason login is: it
/// creates the account every later session belongs to. See [`setup`].
pub const SETUP_PATH: &str = "/auth/setup";

/// Paths served without an identity. The rest of the API is closed by default.
/// `/auth/me` is the capability probe a client calls before it knows whether it
/// is logged in, `/auth/logout` must work with a cookie the server has
/// already forgotten, which is exactly the case a browser retries, and
/// `/auth/setup` runs when no account exists at all, so there is no identity
/// for the guard to find and it would otherwise 401 the one route the wizard
/// has.
/// The three single sign-on paths are public for the same reason login is:
/// the browser reaching them has no session yet. The callback is not
/// unprotected for it - it authenticates on a single-use state this process
/// generated, matched against a cookie only the browser that started the
/// sign-in holds. See [`super::oidc`].
///
/// One of the three is public by PATH and not by method: `oidc::LOGIN_PATH`
/// serves the `GET` that starts a sign-in with no session, and also the `POST`
/// that starts LINKING an identity to the account already signed in, which
/// calls `require_account` inside the handler and is under the CSRF check like
/// every other `POST`. This list is a path list, so it exempts both; the guard
/// that matters for the second one lives in the handler rather than here, and
/// that is the first thing to check when reading this exemption.
const PUBLIC_PATHS: [&str; 18] = [
    LOGIN_PATH,
    "/auth/logout",
    "/auth/me",
    SETUP_PATH,
    super::oidc::LOGIN_PATH,
    super::oidc::CALLBACK_PATH,
    super::oidc::PROVIDERS_PATH,
    // A client registers itself before anybody has signed in anywhere, so
    // there is no identity it could carry here. What bounds it instead is a
    // body limit of its own, a burst limit, a ceiling and a prune, none of
    // which need a caller to be anybody. See `super::oauth::register`.
    super::oauth::REGISTER_PATH,
    // And a client sends a browser here before that browser has signed in
    // anywhere either - the consent screen it redirects to is what needs an
    // account, and it is guarded. Nothing is granted by this route. See
    // `super::oauth::authorize`.
    super::oauth::AUTHORIZE_PATH,
    // Where the client comes back with the code a person just granted it. It
    // has no session and never will: what it takes away from this route is the
    // credential it authenticates with from then on, checked at the MCP gate.
    // What proves it may have one is the PKCE verifier behind the challenge the
    // authorization was started with. See `super::oauth::token`.
    super::oauth::TOKEN_PATH,
    // Where a client ends a grant it holds. Like the token route, the proof is
    // the token in the body, never a session. See `super::oauth::revoke`.
    super::oauth::REVOKE_PATH,
    // Where GitHub sends the browser back after a link. It is a browser
    // landing, so a lost session must not answer a raw 401: the handler
    // calls `require_account` itself and sends a browser without one to the
    // profile, which asks for a sign-in. Nothing is taken, exchanged or
    // linked without the session that started the link. See
    // `super::github_link::callback`.
    super::github_link::CALLBACK_PATH,
    // The single-use link an agent session hands its person to connect
    // GitHub. A browser landing too, opened from a chat where nobody can say
    // whether the browser is signed in: without a session it is sent to sign
    // in and back, never a raw 401. The nonce proves nothing on its own; the
    // handler spends it only for a signed-in session of the very account it
    // was made for. See `super::github_link::go`.
    super::github_link::GO_PATH,
    // Where GitHub delivers the App's webhook events. The proof is the
    // signature over the body (`X-Hub-Signature-256` under the App's
    // webhook secret), never a session: GitHub has none, and a browser's
    // session is worth nothing here. Listed for completeness only: `guard`
    // hands a POST to this path to the handler before it resolves anybody
    // or checks CSRF, and the handler refuses every delivery whose
    // signature does not verify before it reads anything else. See
    // `super::github_webhook::receive`.
    super::github_webhook::PATH,
    // Where GitHub sends the browser back after creating the instance's App
    // from a manifest. A browser landing like the link callback: a lost
    // session gets a page, never a raw 401. The handler requires an admin
    // itself, and stores nothing without the state that admin's own session
    // was handed with the form. See `super::github_app_create::created`.
    super::github_app_create::CREATED_PATH,
    // Where GitHub sends the browser after the App was installed. It only
    // redirects to the settings page and reads nothing GitHub sent. See
    // `super::github_app_create::setup`.
    super::github_app_create::SETUP_PATH,
    // The two invite routes a person holding a link reaches before they have
    // an account here. Confirm reads what a link offers and redeems nothing;
    // redeem takes it, under the CSRF check below like every POST (a request
    // with no account has no token to echo, and a signed-in one echoes its
    // session's). The token in the body is the proof, refused per address on
    // a throttle. See `super::invite_redeem`.
    super::invite_redeem::CONFIRM_PATH,
    super::invite_redeem::REDEEM_PATH,
];

/// The three auth settings, resolved once when the HTTP surface is built.
///
/// Startup-effective by design, like `service.read_only`: the trusted header is
/// parsed into a [`HeaderName`] here so a typo is a clear startup error rather
/// than a header that silently never matches, and so no request pays for the
/// parse.
#[derive(Clone, Debug)]
pub struct AuthCfg {
    /// The header a trusted proxy names the authenticated user in, from
    /// `auth.trusted_header`. `None` means the path is off.
    pub trusted_header: Option<HeaderName>,
    /// Whether the standard forward-auth quartet names the signed-in user,
    /// from `auth.proxy_headers`. `false` means no `Remote-*` header is
    /// believed, whatever a client sends.
    pub proxy_headers: bool,
    /// The role a forward-auth identity is provisioned at, from
    /// `auth.oidc.default_role`.
    ///
    /// The single sign-on key rather than one of its own: both modes are an
    /// external authenticator asserting a person this instance has never seen,
    /// and one answer to "what may a newcomer do here" is easier to reason
    /// about than two. Unset means [`DEFAULT_OIDC_ROLE`], the least privileged
    /// one.
    pub proxy_role: Role,
    /// Whether a request carrying no identity is served anyway, from
    /// `auth.anonymous`.
    pub anonymous: bool,
    /// Whether every MCP connection over HTTP requires authentication with a
    /// personal MCP token, from `auth.mcp`.
    pub mcp: bool,
    /// Whether OAuth is served for MCP clients, from `auth.oauth`. Requires
    /// `mcp`, since the tokens it issues are checked at that gate.
    pub oauth: bool,
    /// How many accounts external provisioning may mint in total, from
    /// `auth.max_users`: the trusted header, the forward-auth headers and
    /// single sign-on all count against the one cap. Only minting a *new*
    /// account is capped; an existing one always resolves, and the
    /// `crystalline users` CLI is never capped. A new invite link is refused
    /// once the accounts plus the pending links reach it, and redeeming a
    /// link that makes an account is refused once the accounts reach it.
    pub max_users: usize,
    /// Whether the owner or a manager of a private domain may make invite
    /// links to it, from `auth.invites.managers`. Admins always may.
    pub invites_managers: bool,
}

impl Default for AuthCfg {
    fn default() -> AuthCfg {
        AuthCfg {
            trusted_header: None,
            proxy_headers: false,
            proxy_role: DEFAULT_OIDC_ROLE,
            anonymous: false,
            mcp: false,
            oauth: false,
            max_users: crystalline_core::config::DEFAULT_MAX_USERS,
            invites_managers: false,
        }
    }
}

impl AuthCfg {
    /// Read the auth settings out of `config`, validating the header name and
    /// refusing the one combination that has no meaning.
    ///
    /// The settings layer only checks that the value is non-empty and has no
    /// whitespace (see `settings::set_trusted_header`), which still admits
    /// names HTTP does not allow. Rejecting those here means an operator who
    /// mistypes learns at startup instead of wondering why their proxy's header
    /// is ignored.
    ///
    /// The two header modes together are refused rather than ordered: they are
    /// two answers to one question, an instance that carried both would believe
    /// whichever header arrived first, and an operator who set both meant one
    /// of them. Refusing at startup is the one moment they are still watching.
    ///
    /// `mcp` is the effective `auth.mcp` (the engine's, resolved from the
    /// address the HTTP endpoint binds), and `auth.oauth` follows it, so the
    /// guard below compares the two answers the gate itself serves.
    pub fn resolve(
        config: &GlobalConfig,
        mcp: &crystalline_core::config::McpAuth,
    ) -> anyhow::Result<AuthCfg> {
        let trusted_header = match config.auth_trusted_header() {
            Some(raw) => Some(HeaderName::try_from(raw.to_ascii_lowercase()).with_context(
                || format!("auth.trusted_header is not a valid HTTP header name: '{raw}'"),
            )?),
            None => None,
        };
        let proxy_headers = config.auth_proxy_headers();
        if proxy_headers && trusted_header.is_some() {
            anyhow::bail!(
                "pick one: auth.trusted_header names a custom header, auth.proxy_headers \
                 trusts the standard Remote-* set"
            );
        }
        // Guaranteed parseable by the settings layer, which stores a role it
        // already parsed; an environment variable can still carry anything, so
        // an unreadable value falls back rather than refusing to serve.
        let proxy_role = config
            .auth_oidc()
            .and_then(|oidc| oidc.default_role.as_deref())
            .and_then(|raw| raw.parse::<Role>().ok())
            .unwrap_or(DEFAULT_OIDC_ROLE);
        let oauth = mcp.oauth(config);
        let mcp = mcp.on;
        if oauth && !mcp {
            anyhow::bail!(
                "auth.oauth needs auth.mcp: OAuth issues the credential the MCP gate \
                 checks, and with the gate off nothing would check it"
            );
        }
        Ok(AuthCfg {
            trusted_header,
            proxy_headers,
            proxy_role,
            anonymous: config.auth_anonymous(),
            mcp,
            oauth,
            max_users: config.auth_max_users(),
            invites_managers: config.auth_invites_managers(),
        })
    }
}

/// Who the current request is. Resolved once by `guard` and handed to every
/// handler through the request extensions, so a route never repeats the store
/// lookups the guard already did.
#[derive(Clone, Debug, Default)]
pub struct Identity {
    /// The account behind the request, if any. Anonymous access has none.
    pub user: Option<User>,
    /// The CSRF token of the session this identity came from. `None` for the
    /// anonymous path, which has no session, and for a trusted-header identity
    /// that has not called `/auth/me` yet: that probe mints it one, and this
    /// adopts the token whenever the cookie names the same account.
    pub csrf: Option<String>,
    /// Whether this request is being served as the anonymous viewer.
    pub anonymous: bool,
}

/// Who a request is being served as, once a guard has allowed it through.
/// Anonymous access has no account behind it, so it carries no user row.
#[derive(Clone, Debug)]
pub enum Caller {
    /// A real account.
    Account(User),
    /// The anonymous viewer `auth.anonymous` allows.
    Anonymous,
}

impl Caller {
    /// What this caller may do. The anonymous viewer is exactly a viewer.
    pub fn role(&self) -> Role {
        match self {
            Caller::Account(user) => user.role,
            Caller::Anonymous => Role::Viewer,
        }
    }

    /// The account name, or `anonymous` when there is no account. Suitable for
    /// a log line or a write's provenance, never for an authorization decision.
    pub fn name(&self) -> &str {
        match self {
            Caller::Account(user) => &user.name,
            Caller::Anonymous => "anonymous",
        }
    }
}

/// Roles ordered least to most privileged, for the `at least` comparison the
/// guards make. A local mapping rather than an `Ord` on [`Role`]: the ordering
/// is an authorization rule of this layer, not a property of the stored value.
fn rank(role: Role) -> u8 {
    match role {
        // The instance gate admits a knowledge-`none` account wherever it
        // admits a viewer: which domains it reads is decided per domain (it
        // reads no shared domain, and a private one by its membership), and it
        // must reach its own account, its tokens and the Reflection.
        Role::None | Role::Viewer => 0,
        Role::Editor => 1,
        Role::Admin => 2,
    }
}

impl Identity {
    /// What this request may see, as the one value every read below this layer
    /// is threaded with.
    ///
    /// Resolved here and nowhere else on this surface: `guard` already did
    /// the store lookups, so a handler that re-derived who somebody is would be
    /// a second answer to a question that has one. An account maps to
    /// [`Scope::User`] carrying the store's own spelling of the login name -
    /// the acl and membership rows are keyed on the folded name, so a raw
    /// header or cookie value would miss them - and everything else, the
    /// anonymous viewer tier included, maps to [`Scope::Anonymous`], which sees
    /// what is shared and no private domain.
    ///
    /// `admin` rides along rather than being read back a table deeper, because
    /// this layer is the authority on it (see [`Scope::User::admin`]).
    /// [`Scope::Unrestricted`] is deliberately unreachable from here: nothing
    /// arriving over HTTP is the machine owner.
    pub fn scope(&self) -> Scope {
        match &self.user {
            Some(user) => Scope::User {
                account: user.name.clone(),
                admin: user.role == Role::Admin,
            },
            None => Scope::Anonymous,
        }
    }

    /// Which browser session this request came from, as the join registry's
    /// [`crate::join::Holder`].
    ///
    /// **The CSRF token is the id**, because it is the one per-session value
    /// every identity path already resolves and the only one a WebSocket
    /// upgrade can be asked about: a browser puts no header on an upgrade, and
    /// a key in a query string is written to every log and proxy on the way.
    /// It is not used as a credential here - nothing is authorized by matching
    /// it - only as the name of the session, which is what a join has to be
    /// keyed to so one window's is not another's and neither is that person's
    /// agent's.
    ///
    /// `None` for a request with no account: a link binds to an account, so
    /// there is no join for an anonymous caller to hold.
    ///
    /// The fallback is for a real identity with no session row anywhere to
    /// take a token from. In the header-auth modes that is rarer than it
    /// sounds: `header_mode_csrf` prefers the cookie's token and otherwise
    /// falls back to that account's newest live session, so those requests
    /// usually carry a minted token - and two windows of that account then
    /// share it, which is one browser holder per account in those modes and is
    /// what a forward-auth proxy gives them anyway, the proxy being the
    /// session there. Only an account with no live session at all reaches this
    /// line, and naming it by the account can never collide with a minted
    /// token, which is random hex and carries no colon.
    pub fn holder(&self) -> Option<crate::join::Holder> {
        let user = self.user.as_ref()?;
        Some(crate::join::Holder::Browser(match &self.csrf {
            Some(csrf) => csrf.clone(),
            None => format!("account:{}", user.name),
        }))
    }

    /// The caller, when the request may be served at viewer level or above.
    /// 401 when the request carries no identity at all.
    pub fn require_viewer(&self) -> Result<Caller, ApiError> {
        self.require(Role::Viewer)
    }

    /// The account behind the request, when what follows is decided by
    /// something other than the instance role: a private domain's membership,
    /// or a surface that acts only on the caller's own account (its MCP tokens,
    /// its single sign-on identities).
    ///
    /// [`Identity::require_viewer`] is the whole role check (a domain
    /// invitation is what grants the rest), but its [`Caller::Anonymous`]
    /// variant is not an account: the membership records are keyed on login
    /// names, so an identity with none can only ever resolve to
    /// [`crate::scope::DomainRight::None`] on a private domain. That case is
    /// 401 rather than 403, for the reason [`Identity::require_admin`] answers
    /// 401 to it too - logging in is exactly what fixes it - and answering it
    /// here rather than one check later is what keeps the anonymous tier's
    /// answer on these routes the same 401 every other write on this surface
    /// gives it.
    pub fn require_account(&self) -> Result<User, ApiError> {
        match self.require_viewer()? {
            Caller::Account(user) => Ok(user),
            Caller::Anonymous => Err(ApiError::unauthorized(
                "this request is served as the anonymous viewer, which has no \
                 account of its own - nothing to be a member of anything, and \
                 nothing to hold tokens or identities: log in first",
            )),
        }
    }

    /// The caller, when the request may mutate content. 403 for a viewer
    /// account, 401 for the anonymous viewer and for no identity at all:
    /// anonymous identities can NEVER write, whatever the deployment mode,
    /// and logging in is what would change that.
    pub fn require_editor(&self) -> Result<Caller, ApiError> {
        self.require(Role::Editor)
    }

    /// The caller, when the request may be served at admin level. 403 when an
    /// account is authenticated but not privileged enough, 401 when there is no
    /// account to judge: the anonymous viewer can log in to become an admin, so
    /// it is told to authenticate rather than that it is forbidden.
    pub fn require_admin(&self) -> Result<Caller, ApiError> {
        self.require(Role::Admin)
    }

    /// The caller, when the request may drive this instance's share surfaces.
    ///
    /// The one rule, in one place, for the routes that act on a team
    /// repository AND for the capability probe that tells a client whether to
    /// draw them at all. Two readers of one predicate rather than two copies
    /// of it: a client that drew a share card the routes then refused, or hid
    /// one they would have served, is worse than either answer on its own.
    ///
    /// The gate moves with `github.share_identity`, because what it protects
    /// moves with it: in `instance` mode every share goes out on the one
    /// machine credential and carries nobody's own name, so it stays admin
    /// only; in `personal` mode the share is signed by the acting account's
    /// own GitHub identity, which is the accountability the admin gate stood
    /// in for, so the role that may already write the knowledge may propose it
    /// too. A viewer never may, in either mode.
    pub fn may_share(&self, mode: ShareIdentityMode) -> Result<Caller, ApiError> {
        match mode {
            ShareIdentityMode::Instance => self.require_admin(),
            ShareIdentityMode::Personal => self.require_editor(),
        }
    }

    fn require(&self, min: Role) -> Result<Caller, ApiError> {
        if let Some(user) = &self.user {
            if rank(user.role) >= rank(min) {
                return Ok(Caller::Account(user.clone()));
            }
            return Err(ApiError::forbidden(format!(
                "this account's knowledge level is {}, and {min} access is required",
                user.role
            )));
        }
        if self.anonymous && rank(min) == rank(Role::Viewer) {
            return Ok(Caller::Anonymous);
        }
        Err(ApiError::unauthorized(
            "this request carries no identity: log in first",
        ))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Identity {
    type Rejection = ApiError;

    /// Read what `guard` resolved. A missing identity is a wiring mistake
    /// (a route mounted outside the guarded router), never a caller error, so
    /// it fails as a 500 rather than quietly serving the request unidentified.
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Identity, ApiError> {
        parts
            .extensions
            .get::<Identity>()
            .cloned()
            .ok_or_else(|| ApiError::internal("this route was served without the auth middleware"))
    }
}

/// Resolve the identity, enforce CSRF and close every non-public path, then run
/// the route with the identity attached.
///
/// One middleware rather than three layers: the three steps share the store
/// lookups that resolving costs, and their order is the security property. It
/// runs for the whole `/api/v1` router including its fallback, so an unknown
/// path answers 401 rather than mapping out the API for an unauthenticated
/// caller.
pub async fn guard(
    State(state): State<RestState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    // Routing is done here, so the request's log lines learn its route.
    super::request_id::note(&req, None);
    // The GitHub App's webhook: no identity is resolved (a header mode
    // could otherwise provision an account) and no CSRF token is asked for.
    // GitHub carries neither; the handler's signature check is the gate,
    // and it extracts no `Identity`. Only the POST: any other method goes
    // through the guard like every other path.
    if req.method() == axum::http::Method::POST && req.uri().path() == super::github_webhook::PATH {
        return Ok(next.run(req).await);
    }
    // The domain-path step ahead of routing may have resolved the caller
    // already; its answer, success or refusal, is this request's answer.
    let identity = match req
        .extensions_mut()
        .remove::<ResolvedIdentity>()
        .and_then(ResolvedIdentity::take)
    {
        Some(resolved) => resolved?,
        None => resolve(&state, req.headers()).await?,
    };
    super::request_id::note(&req, identity.user.as_ref().map(|user| user.name.as_str()));
    check_csrf(&identity, &req)?;
    if !PUBLIC_PATHS.contains(&req.uri().path()) {
        identity.require_viewer()?;
    }
    // Decided before the handler takes the request, told once it answered.
    let usage = state.engine.usage();
    let counted = usage.and_then(|_| super::usage::of_request(&identity, &req));
    req.extensions_mut().insert(identity);
    let response = next.run(req).await;
    if let (Some(usage), Some((account, action))) = (usage, counted)
        && response.status().as_u16() < 400
    {
        usage.acted(&account, Door::Web, action);
    }
    Ok(response)
}

/// The caller a step ahead of [`guard`] already resolved for this request,
/// handed on through the request extensions so a request resolves its caller
/// once: resolving reads the accounts store, and a header mode may even
/// provision an account. Taken out exactly once, by the guard; a request
/// extension is set only by this server, never by a client.
#[derive(Clone)]
pub(crate) struct ResolvedIdentity(
    std::sync::Arc<std::sync::Mutex<Option<Result<Identity, ApiError>>>>,
);

impl ResolvedIdentity {
    /// Wrap one resolution.
    pub(crate) fn new(resolved: Result<Identity, ApiError>) -> ResolvedIdentity {
        ResolvedIdentity(std::sync::Arc::new(std::sync::Mutex::new(Some(resolved))))
    }

    /// The resolution, the first time it is asked for.
    fn take(self) -> Option<Result<Identity, ApiError>> {
        self.0.lock().ok()?.take()
    }
}

#[cfg(test)]
tokio::task_local! {
    /// How many times [`resolve`] ran inside the task a test scoped it to.
    pub(crate) static RESOLVE_COUNT: std::cell::Cell<usize>;
}

/// A header mode, then the session cookie, then anonymous, then nothing.
pub(crate) async fn resolve(state: &RestState, headers: &HeaderMap) -> Result<Identity, ApiError> {
    #[cfg(test)]
    let _ = RESOLVE_COUNT.try_with(|count| count.set(count.get() + 1));
    if let Some(name) = &state.auth_cfg.trusted_header
        && let Some(raw) = headers.get(name)
        && let Ok(value) = raw.to_str()
        && !value.trim().is_empty()
    {
        // The store folds the name, so a proxy that sends `Ada` today and `ada`
        // tomorrow keeps one account, and it hands disabled accounts back like
        // any other: refusing them is this layer's job.
        // Before the account exists, so a second request for the same newcomer
        // takes the same step and never acts ahead of it.
        // Past the account cap the store refuses a new name anyway, so a proxy
        // that sends a new value on every request costs no walk of the drafts.
        if state.auth.user_count().await? < state.auth_cfg.max_users {
            super::users_api::clear_name_for_new_account(state, value, false).await?;
        }
        let user = state
            .auth
            .ensure_user(value, Role::Viewer, state.auth_cfg.max_users)
            .await
            .map_err(|e| {
                // The header named an identity this instance will not
                // provision: the caller cannot fix it, the operator can. Told
                // apart by kind rather than by substring, so rewording the
                // store's sentence cannot turn this into a 500.
                match StoreRefusal::kind_of(&e) {
                    Some(RefusalKind::CapReached) => super::users_api::account_cap_refusal(&e),
                    // The header names an agent: no sign-in path reaches one.
                    Some(RefusalKind::InvalidName | RefusalKind::NameTaken) => {
                        ApiError::forbidden(format!("{e:#}"))
                    }
                    _ => ApiError::store_failure(e),
                }
            })?;
        if user.disabled {
            return Err(ApiError::forbidden("this account is disabled"));
        }
        let csrf = header_mode_csrf(state, headers, &user).await?;
        return Ok(Identity {
            user: Some(user),
            csrf,
            anonymous: false,
        });
    }
    // The forward-auth quartet. Nothing here is read at all while the mode is
    // off, which is the property that makes a spoofed `Remote-User` worth
    // exactly nothing on a default install; and a request that carries no
    // `Remote-User` while the mode IS on falls through to the session path
    // below rather than becoming anybody, so turning the mode on escalates
    // nobody.
    if state.auth_cfg.proxy_headers
        && let Some(subject) = forwarded_subject(headers)?
    {
        let user = proxy_header_user(state, &subject, headers).await?;
        let csrf = header_mode_csrf(state, headers, &user).await?;
        return Ok(Identity {
            user: Some(user),
            csrf,
            anonymous: false,
        });
    }
    for presented in cookie_values(headers, SESSION_COOKIE) {
        if let Some((user, csrf)) = state.auth.session_user(&presented).await? {
            return Ok(Identity {
                user: Some(user),
                csrf: Some(csrf),
                anonymous: false,
            });
        }
    }
    Ok(Identity {
        user: None,
        csrf: None,
        anonymous: state.auth_cfg.anonymous,
    })
}

/// Who a held request's credentials name now, for an open event stream
/// re-checking the account it was opened as, `account` (folded). The same
/// credential [`resolve`] would pick, read without writing anything: no
/// session prune, no `last_seen_at` stamp, no account provisioned, no
/// identity link pruned. A stream asks this every few seconds for the life
/// of a tab, and [`resolve`]'s writes would record each open tab as a fresh
/// sighting and queue every stream behind the store's writes.
///
/// In a header mode the proxy asserts the same header on every request, and
/// the held one never changes, so what can change is the account itself: it
/// is read by name. With a session cookie the session is read, so a logout
/// or a revocation shows. `Ok(None)` when nothing live answers: the session
/// is gone or the account is gone or disabled.
pub(crate) async fn resolve_quiet(
    state: &RestState,
    headers: &HeaderMap,
    account: &str,
) -> Result<Option<User>, ApiError> {
    let trusted = state.auth_cfg.trusted_header.as_ref().is_some_and(|name| {
        headers
            .get(name)
            .and_then(|raw| raw.to_str().ok())
            .is_some_and(|value| !value.trim().is_empty())
    });
    let proxied = state.auth_cfg.proxy_headers && forwarded_subject(headers)?.is_some();
    if trusted || proxied {
        return Ok(state
            .auth
            .user(account)
            .await?
            .filter(|user| !user.disabled));
    }
    for presented in cookie_values(headers, SESSION_COOKIE) {
        if let Some(user) = state.auth.session_user_quiet(&presented).await? {
            return Ok(Some(user));
        }
    }
    Ok(None)
}

/// Every value a cookie called `name` arrived with, in the order the `Cookie`
/// headers list them.
///
/// `CookieJar` keeps one cookie per name, the first one listed since axum-extra
/// 0.12.7 and the last one before. Two instances on one host whose cookie paths
/// overlap (a root instance beside a prefixed one, or `/team` beside `/team/kb`)
/// both put a cookie of that name on the same request, and the browser lists the
/// longest path first, which is this instance's. So every reader tries each
/// value in this order and takes the first one that resolves. At the root one
/// value arrives and nothing changes.
pub(crate) fn cookie_values(headers: &HeaderMap, name: &str) -> Vec<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| Cookie::parse_encoded(cookie.to_owned()).ok())
        .filter(|cookie| cookie.name() == name)
        .map(|cookie| cookie.value().to_string())
        .collect()
}

/// The CSRF token a header-mode identity's mutating requests must echo.
///
/// The settlement gives a header identity a real session too: `/auth/me` mints
/// it and this adopts its token. The cookie is preferred when it names the same
/// account the header does, so a browser echoes the token of the session it
/// actually holds. A cookie for anyone else (the proxy re-mapped the identity)
/// is ignored: the header is the authority in this mode.
///
/// With no usable cookie, fall back to the account's own live session. In these
/// modes the cookie carries nothing the header has not already said, so binding
/// the token to it would lock out exactly the callers that have none: a client
/// that keeps no cookie jar, a device whose cookie went stale, and the second of
/// two tabs opened at once, which is handed a reused session precisely because
/// it has no token of its own to be given. What the token proves is unchanged
/// either way - that whoever sent this read an `/auth/me` answer for this
/// identity, which no other origin can do while no CORS layer exists.
async fn header_mode_csrf(
    state: &RestState,
    headers: &HeaderMap,
    user: &User,
) -> Result<Option<String>, ApiError> {
    let mut from_cookie = None;
    for presented in cookie_values(headers, SESSION_COOKIE) {
        if let Some((session_user, csrf)) = state.auth.session_user(&presented).await?
            && session_user.name == user.name
        {
            from_cookie = Some(csrf);
            break;
        }
    }
    match from_cookie {
        Some(csrf) => Ok(Some(csrf)),
        None => Ok(state.auth.newest_session_csrf(&user.name).await?),
    }
}

/// The person a forward-auth proxy is asserting, folded into the form the
/// identity key is stored in, or `None` when it is asserting nobody.
///
/// Folded because the proxy is naming a person, not quoting a provider's opaque
/// subject: one that sends `Ada` today and `ada` tomorrow means the same person
/// both times, and two accounts would be the wrong answer. An absent or blank
/// header is not an identity and not an error - the request simply falls
/// through to the session path. A value that cannot be a login name is refused
/// `403`, the same answer the trusted-header mode gives it: the caller cannot
/// fix their proxy's header, and the operator can.
fn forwarded_subject(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(raw) = forwarded_header(headers, REMOTE_USER_HEADER)? else {
        // A header that arrived but is not readable as text says something,
        // even though nothing in it can be believed: a proxy forwarding a name
        // with a non-ASCII byte in it would otherwise get exactly the silence
        // an absent header gets, while an unusable ASCII name gets a loud 403.
        // The value is never logged; that it was unreadable is the whole point.
        if headers
            .get(REMOTE_USER_HEADER)
            .is_some_and(|value| value.to_str().is_err())
        {
            tracing::warn!(
                "{REMOTE_USER_HEADER} arrived with a value that is not ASCII text, so it names \
                 nobody and this request falls through to the ordinary session path"
            );
        }
        return Ok(None);
    };
    normalize_account_name(raw)
        .map(Some)
        .map_err(|err| ApiError::forbidden(format!("{err:#}")))
}

/// One forward-auth header's trimmed value, refusing a name that arrived more
/// than once.
///
/// `HeaderMap::get` picks one of however many values came under a name, and
/// which one is arrival order. In this mode that would decide who the caller
/// is: a proxy that appends its own `Remote-User` rather than replacing the
/// client's copy - the half-satisfied version of the trust boundary this mode
/// documents - would serve whichever won, with nothing anywhere saying so.
/// Refusing costs nothing and turns a silent compromise into a visible
/// failure, so the three single-valued headers are refused on a duplicate, not
/// only the one that names the person: a duplicate anywhere among them is the
/// same tell about the proxy in front. The refusal names which header it was,
/// because "the proxy sends this one twice" is the fact an operator has to act
/// on and the message otherwise describes a fault they cannot locate.
///
/// `Remote-Groups` is NOT one of them and does not come through here: a list
/// header is legitimately repeated once per element, and refusing a proxy for
/// spelling one group per line would be refusing correct behaviour. See
/// [`forwarded_group_list`].
fn forwarded_header<'h>(headers: &'h HeaderMap, name: &str) -> Result<Option<&'h str>, ApiError> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(ApiError::forbidden(format!(
            "the forward-auth header '{name}' arrived more than once: the proxy must strip \
             client-supplied copies and set them itself"
        )));
    }
    Ok(value
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|value| !value.is_empty()))
}

/// The groups a proxy forwards, parsed and nothing more.
///
/// Claim mapping is not built: no group decides a role, a membership or a
/// visibility here, and until it does, reading this header changes nothing
/// about what the caller may do. The parse exists so the layer that will map
/// them slots in where the values already are, rather than starting from the
/// header again.
fn forwarded_groups(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|group| !group.is_empty())
        .map(str::to_string)
        .collect()
}

/// Every group the proxy forwarded, however it chose to spell the list.
///
/// A list-valued header may arrive as one comma-separated value or as one
/// header line per element, and both are correct: RFC 9110 says a recipient may
/// join repeated field lines of a list-valued field with commas without
/// changing the meaning. So this joins rather than refuses, which is the whole
/// difference between this reader and [`forwarded_header`] - the other three
/// headers name one thing each, and a second copy of one of those is a fault.
///
/// A value that is not readable as text is skipped rather than refused: no
/// group decides anything yet, so an unusable one costs nothing, while
/// refusing the request over it would turn a cosmetic header into an outage.
fn forwarded_group_list(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(REMOTE_GROUPS_HEADER)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(forwarded_groups)
        .collect()
}

/// The address the proxy's `Remote-Email` header gives `user`, or `None` when
/// it changes nothing.
///
/// Every request in this mode carries the headers, so a resolver that wrote
/// them back each time would put a database write, under the store's own guard,
/// in front of every authenticated read on the instance. Comparing first makes
/// the write what it should be: something that happens when the person's
/// address actually changed at the provider.
///
/// An absent header asks for nothing rather than asking for a clear: a proxy
/// that stopped sending `Remote-Email` has said nothing about whether the
/// person still has an address, which is the same rule the single sign-on path
/// applies to an absent claim.
///
/// `Remote-Name` is not read here at all. It names the account when the
/// account is created ([`provision_forwarded_user`]) and never after: the
/// display name then belongs to the person, who may change it in their
/// profile, and a proxy that kept restating its own spelling would undo that
/// on the next request.
fn email_update<'h>(user: &User, email: Option<&'h str>) -> Option<&'h str> {
    email
        .map(str::trim)
        .filter(|value| !value.is_empty() && Some(*value) != user.email.as_deref())
}

/// The account a forward-auth request is served as: the one linked to
/// `(proxy, subject)`, or a fresh one provisioned on first sight.
///
/// The lookup is by identity link and never by account name, which is what
/// keeps this mode from being a silent takeover: a local `ada` who signs in
/// with a password is a different person from whoever the proxy calls `ada`
/// until an admin says otherwise, and the store's uniquifier gives the newcomer
/// a name of their own. The subject is the durable key through every rename the
/// proxy ever performs.
async fn proxy_header_user(
    state: &RestState,
    subject: &str,
    headers: &HeaderMap,
) -> Result<User, ApiError> {
    let display = forwarded_header(headers, REMOTE_NAME_HEADER)?;
    let email = forwarded_header(headers, REMOTE_EMAIL_HEADER)?;
    let groups = forwarded_group_list(headers);
    if !groups.is_empty() {
        tracing::debug!(
            groups = groups.join(","),
            "groups seen but claim mapping is not built"
        );
    }
    let user = match state.auth.linked_user(PROXY_ISSUER, subject).await? {
        Some(user) => user,
        None => provision_forwarded_user(state, subject, display, email).await?,
    };
    // Refused before anything is written back: a disabled account is not a
    // person whose address we go on maintaining.
    if user.disabled {
        return Err(ApiError::forbidden("this account is disabled"));
    }
    // The sighting. `ensure_user` stamps one for the trusted-header mode and
    // `session_user` for the cookie mode; this path resolves through the
    // identity link and would otherwise leave every forward-auth account
    // reading as never seen. The returned row is the one read a moment ago, so
    // what a caller sees is the previous sighting rather than this one, which
    // is what "last seen" means anyway.
    state.auth.mark_seen(&user.name).await?;
    match email_update(&user, email) {
        Some(email) => Ok(state.auth.refresh_email(&user.name, Some(email)).await?),
        None => Ok(user),
    }
}

/// The login name a forwarded identity's account is created under.
///
/// The same derivation a first sign-on uses, for the same reason: the subject
/// is whatever the proxy chose to call somebody, and the store's own guard
/// ([`normalize_account_name`]) only trims, folds and refuses whitespace - it
/// bounds no length and admits any character, so `ada/../bob` would become an
/// account name no `/api/v1/users/{name}` route can address and a multi-kilobyte
/// header value would become a multi-kilobyte name. Sanitizing here changes
/// nothing about identity: the link keeps the proxy's spelling as the subject,
/// which is the key the next request arrives with. Only the human-facing name
/// is derived, and the store uniquifies it from there.
fn desired_account_name(subject: &str) -> String {
    sanitize_account_name(subject).unwrap_or_else(|| PROXY_FALLBACK_ACCOUNT_NAME.to_string())
}

/// The login name a forwarded identity falls back to when its subject carries
/// nothing name-shaped at all.
///
/// Not the sign-on path's `sso-user`: this account never met a sign-on
/// provider, and the name is what an operator reads in the user list when they
/// go looking for whoever this is. Uniquified like any other derived name, so a
/// second such identity becomes `proxy-user-2`.
pub(super) const PROXY_FALLBACK_ACCOUNT_NAME: &str = "proxy-user";

/// Mint the account behind a forwarded identity, linking it to
/// `(proxy, subject)` in the same transaction.
///
/// One store call rather than an account insert followed by a link: two
/// requests for one newcomer can arrive at once, and the loser of that race
/// must leave no half-made account behind. The loser instead re-reads the
/// winner's link, because a sign-in that did work should not answer an error.
async fn provision_forwarded_user(
    state: &RestState,
    subject: &str,
    display: Option<&str>,
    email: Option<&str>,
) -> Result<User, ApiError> {
    let provisioned = super::users_api::provision_clear(
        state,
        &desired_account_name(subject),
        state.auth.provision_linked_user(
            PROXY_ISSUER,
            subject,
            &desired_account_name(subject),
            display,
            email,
            state.auth_cfg.proxy_role,
            state.auth_cfg.max_users,
        ),
    )
    .await?;
    match provisioned {
        Ok(user) => Ok(user),
        Err(err) => {
            if let Some(user) = state.auth.linked_user(PROXY_ISSUER, subject).await? {
                return Ok(user);
            }
            // The one refusal a caller cannot act on and an operator can.
            // Unlike the trusted-header path there is no name refusal to
            // classify here: the subject was normalized before this ran and
            // the desired name is derived, so both are names by the time the
            // store sees them.
            match StoreRefusal::kind_of(&err) {
                Some(RefusalKind::CapReached) => Err(super::users_api::account_cap_refusal(&err)),
                _ => Err(ApiError::store_failure(err)),
            }
        }
    }
}

/// Refuse a mutating request that does not echo its session's CSRF token.
///
/// One rule, for every identity mode: every unsafe request from an
/// account-bearing identity echoes its session's token. A cookie session has
/// one from login; a trusted-header identity is minted one by [`me`], which is
/// the probe every client opens on. Neither is waved through, so there is no
/// mode whose writes are protected by something other than this check. Login is
/// exempt because it is what mints the token, and the identities with no account
/// at all pass through here only because they can never reach a write:
/// [`Identity::require_editor`] and [`Identity::require_admin`] refuse the
/// anonymous viewer before any handler runs.
///
/// Historically the trusted-header path carried no token and leaned on the shape
/// a cross-site request is allowed to have instead: `PATCH` and `DELETE` are not
/// simple methods, so another origin cannot send them without a CORS preflight,
/// and the `POST` it can send is refused by [`ApiJson`], which demands
/// `application/json` while a cross-site form can only send
/// `application/x-www-form-urlencoded`, `text/plain` or `multipart/form-data`.
/// That argument is now a second line of defence rather than the only one.
///
/// **No CORS layer exists on this surface and one must not be added without
/// revisiting this check**: allowing a cross-origin preflight would remove the
/// only thing standing between another origin and a trusted-header admin's
/// account.
///
/// [`SETUP_PATH`] is exempt beside login and for the same reason: it runs
/// before the first account exists, so no session and therefore no token can
/// have been issued to echo. An account-less identity would pass the branch
/// below anyway; the exemption is spelled out because it documents why the
/// route is safe pre-session, and because it keeps the one identity that
/// arrives with an account and no token - a trusted-header caller - from being
/// told to fetch a token for an endpoint that is [`gone`] for it either way
/// (with a trusted header configured, that proxy's first request mints an
/// account, which closes setup).
fn check_csrf(identity: &Identity, req: &Request) -> Result<(), ApiError> {
    let path = req.uri().path();
    if req.method().is_safe() || path == LOGIN_PATH || path == SETUP_PATH {
        return Ok(());
    }
    let Some(expected) = identity.csrf.as_deref() else {
        if identity.user.is_some() {
            // An account with no token cannot prove the request came from a
            // same-origin client. A cookie session always has one; this is a
            // trusted-header identity that has not been minted one yet.
            return Err(ApiError::forbidden(format!(
                "this identity carries no CSRF token yet: call GET /auth/me \
                 to obtain one, then echo it in {CSRF_HEADER}"
            )));
        }
        // No account behind the request: there is nothing for another origin
        // to ride. The anonymous viewer never passes require_editor, and a
        // cookie the server has forgotten makes logout a no-op.
        return Ok(());
    };
    // An empty expected token is not a token: it would match an absent header
    // and wave every mutating request through. `create_session` always writes
    // one, so this is unreachable today - but a check that fails open when its
    // own input is missing is the wrong shape to leave lying around, and the
    // read that produces it (`session_user`'s `unwrap_or_default`) is one
    // column rename away from returning it for real.
    if expected.is_empty() {
        return Err(ApiError::forbidden(
            "this session carries no CSRF token: log in again",
        ));
    }
    let got = req
        .headers()
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if constant_time_eq(got.as_bytes(), expected.as_bytes()) {
        return Ok(());
    }
    Err(ApiError::forbidden(format!(
        "this request needs the session's {CSRF_HEADER} header"
    )))
}

/// Compare without an early exit, so the time taken does not narrow down how
/// much of the token an attacker has guessed. Lengths are allowed to leak: a
/// minted token is fixed-width hex, and the length of a token the operator set
/// is not a secret worth the cost of hiding.
pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// What `POST /auth/login` takes.
#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct LoginBody {
    /// The account name, in any casing: the store folds it.
    #[schema(example = "ada")]
    name: String,
    /// The password, checked with argon2id.
    #[schema(example = "correct horse battery staple")]
    password: String,
}

/// What `POST /auth/login` answers with.
///
/// A type rather than an inline `json!`, so the OpenAPI document and the
/// response are one definition. Same for the two below it.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct LoginResponse {
    /// The account that was signed in.
    #[schema(value_type = super::schemas::User)]
    user: User,
    /// The session's CSRF token, which every later mutating request must echo
    /// in the `x-csrf-token` header (see `CSRF_HEADER`).
    ///
    /// The header is named in plain backticks rather than through an intra-doc
    /// link because utoipa copies this comment into the published document,
    /// where a Rust link target reads as noise. Same wherever else a schema
    /// field's comment names something in this crate.
    #[schema(example = "9f2c1d7e4b6a8035")]
    csrf: String,
}

/// What `POST /auth/logout` answers with: an acknowledgement and nothing else,
/// since a logout that found no session is a success too.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct LogoutResponse {
    /// Always true.
    ok: bool,
}

/// What `GET /auth/me` answers with: everything a client needs before it draws
/// anything.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct MeResponse {
    /// The account behind this request, or null when there is none.
    #[schema(value_type = Option<super::schemas::User>)]
    user: Option<User>,
    /// The CSRF token of the session this request arrived on, or null when it
    /// arrived on no session.
    ///
    /// Reissued here, not only by login, because the session cookie is
    /// `HttpOnly` and the token is not stored anywhere a reload survives: a
    /// browser that refreshes holds a live session whose token it can no longer
    /// produce, and would be unable to log out or to write until it logged in
    /// again. This probe is what a client opens on, so it is where the token
    /// belongs.
    ///
    /// Null only for the anonymous viewer, which has no account and can never
    /// write; an identity a proxy asserts (`auth.trusted_header` or
    /// `auth.proxy_headers`) is given a session here on the first call and
    /// handed that same session's token on every later one, so every identity
    /// that can mutate anything carries a token. See the `check_csrf` rule.
    ///
    /// Handing the token back on a `GET` is safe for the same reason handing it
    /// back from login is: no CORS layer exists on this surface, so another
    /// origin can send the request but cannot read the answer. **That is load
    /// bearing - a CORS layer must not be added without revisiting this.**
    #[schema(example = "9f2c1d7e4b6a8035")]
    csrf: Option<String>,
    /// Whether the request is being served as the anonymous viewer.
    anonymous: bool,
    /// Whether this instance refuses content mutations.
    read_only: bool,
    /// Whether no account exists yet, so the first-run setup path is open.
    ///
    /// Read fresh on every probe rather than cached: it is one indexed count
    /// over a table with a handful of rows, and a stale `true` would draw a
    /// wizard whose POST then answers 410 - correct, but baffling. That it
    /// tells an unauthenticated caller "this instance has no accounts yet" is
    /// deliberate: the login page needs to know before any identity exists, and
    /// the state itself is what makes `POST /auth/setup` answer at all.
    needs_setup: bool,
    /// Whether this session may drive the share surfaces: the sync status of a
    /// team domain, the share preview, the share, a withdrawal and a conflict.
    ///
    /// Computed here rather than derived by a client from the role, because
    /// the answer is not a property of the role alone: it is the role read
    /// against `github.share_identity`, which is instance configuration a
    /// browser cannot see. An admin may always; an editor may when this
    /// instance shares as the acting person rather than as the machine; a
    /// viewer and the anonymous reader never may.
    ///
    /// It is a rendering signal, never the gate. Every share route still
    /// refuses on its own, off this same predicate, so a stale or forged
    /// `true` costs a 403 rather than access. What it
    /// buys is a client that does not have to ask a domain's origin whether it
    /// is allowed to ask: an editor on an instance-mode install draws no share
    /// card and issues no request behind it.
    can_share: bool,
    /// Whether this instance serves OAuth for MCP clients, from the effective
    /// `auth.oauth` setting.
    ///
    /// A rendering signal for the profile's connected-clients card, the same
    /// role `can_share` plays for the share surfaces above: an instance that
    /// never turned OAuth on draws no card asking somebody to manage clients
    /// that can never exist. It is not a gate: every `/oauth/*` route refuses
    /// on its own, off `auth.oauth` itself, regardless of what this probe
    /// says, so a stale or forged `true` costs a 404 rather than access.
    ///
    /// `/me/oauth-grants` deliberately does not refuse on the setting. A grant
    /// is the caller's own account state, served like the personal MCP token
    /// surface beside it, so an operator who turns OAuth off leaves every
    /// account still able to see and revoke what it granted - and the grants
    /// are inert at the gate meanwhile. Forging this flag reaches nothing
    /// there either: the route answers the caller's own rows and no others.
    oauth: bool,
    /// The server version, so a mismatched UI can say so.
    #[schema(example = "0.12.0")]
    version: &'static str,
    /// A newer stable release this server's daily update check found, as
    /// `major.minor.patch`, or null.
    ///
    /// Only an admin is told, by the same check the admin routes use; every
    /// other caller gets null. Null as well when the check is off, its last
    /// run failed or is more than 48 hours old, the release is younger than
    /// `update.min_age_hours`, the version is not newer or not a stable
    /// release, the build is not an official one, or `crystalline update now`
    /// would not act for how this server was installed. Read-only: nothing
    /// on this surface updates the server.
    #[schema(example = "0.35.0")]
    update_available: Option<String>,
    /// Whether this server's daily update check is on, why it is off, and
    /// what its last run found, or null.
    ///
    /// Told to an admin alone, by the same rule as `update_available`; every
    /// other caller gets null, and so does an admin of a server with no
    /// daemon behind it. Read-only: the check is turned on or off on the
    /// server, never through this API.
    update_check: Option<UpdateCheck>,
}

/// The state of a server's daily update check, as `crystalline status` says
/// it: on, or off and why, and with the check on what its last run found.
/// With the check off nothing from its last run is told, since a check run by
/// hand writes that whatever the setting is.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct UpdateCheck {
    /// Whether the daily check runs.
    pub on: bool,
    /// Why the check is off; null when it is on.
    pub off_reason: Option<UpdateCheckOff>,
    /// How this server was installed, as the server detected it at start.
    /// Says where the check is turned on: a .deb install running as the
    /// `crystalline` service reads its settings from
    /// `/etc/default/crystalline`.
    pub install: UpdateInstall,
    /// When the last check ran, in RFC 3339, or null when the check is off
    /// or has not run yet.
    #[schema(example = "2026-11-24T09:00:00Z")]
    pub last_checked: Option<String>,
    /// What the last check found, or null when the check is off or has not
    /// run yet. Also null when the last check found a release but this
    /// server cannot read its own version to compare it with.
    pub last_check: Option<UpdateLastCheck>,
}

/// Why a server's daily update check is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCheckOff {
    /// `update.check` is not on, which is the default.
    NotTurnedOn,
    /// `NO_UPDATE_NOTIFIER` is set in the server's environment.
    NoUpdateNotifier,
    /// `CI` is set in the server's environment.
    Ci,
    /// A Docker install, which is updated by pulling the new image.
    Docker,
    /// The Claude Desktop-only bundle, whose newer .mcpb is opened by hand.
    DesktopExtension,
    /// The server has no state folder to keep a check in.
    NoStateFolder,
}

/// How a server was installed, as its update check detected it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateInstall {
    Homebrew,
    Deb,
    Msi,
    Zip,
    Tarball,
    Docker,
    Mcpb,
    Unknown,
}

/// What a server's last update check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateLastCheck {
    /// No release newer than this server's version.
    UpToDate,
    /// A newer release. It is named in `update_available` only when it is
    /// offered: a release younger than `update.min_age_hours`, a check more
    /// than 48 hours old, a pre-release, a build that is not an official one
    /// or an install `crystalline update now` does not act for leaves it
    /// unnamed.
    Newer,
    /// The check failed.
    Failed,
}

impl UpdateCheck {
    /// The state the daemon's `facts` describe. `current` is this server's
    /// own version, which decides whether a release the last check found is
    /// newer; without one a found release gives no `last_check` result, and
    /// only `last_checked` says when the check ran.
    pub fn from_facts(
        facts: &crystalline_core::update::UpdateFacts,
        current: Option<&crystalline_core::version::Precedence>,
    ) -> UpdateCheck {
        use crystalline_core::update::{CheckOutcome, CheckState, InstallMethod, OffReason};
        let off_reason = match facts.check {
            CheckState::On => None,
            CheckState::Off(reason) => Some(match reason {
                OffReason::NotTurnedOn => UpdateCheckOff::NotTurnedOn,
                OffReason::NoUpdateNotifier => UpdateCheckOff::NoUpdateNotifier,
                OffReason::Ci => UpdateCheckOff::Ci,
                OffReason::Docker => UpdateCheckOff::Docker,
                OffReason::DesktopExtension => UpdateCheckOff::DesktopExtension,
                OffReason::NoStateFolder => UpdateCheckOff::NoStateFolder,
            }),
        };
        let install = match facts.method {
            InstallMethod::Homebrew => UpdateInstall::Homebrew,
            InstallMethod::Deb => UpdateInstall::Deb,
            InstallMethod::Msi => UpdateInstall::Msi,
            InstallMethod::Zip => UpdateInstall::Zip,
            InstallMethod::Tarball => UpdateInstall::Tarball,
            InstallMethod::Docker => UpdateInstall::Docker,
            InstallMethod::Mcpb => UpdateInstall::Mcpb,
            InstallMethod::Unknown => UpdateInstall::Unknown,
        };
        let last = facts.cache.as_ref().filter(|_| off_reason.is_none());
        let last_check = last.and_then(|cache| match cache.outcome {
            CheckOutcome::Failed { .. } => Some(UpdateLastCheck::Failed),
            CheckOutcome::Release { .. } => current.map(|current| {
                if cache.newer_release(current).is_some() {
                    UpdateLastCheck::Newer
                } else {
                    UpdateLastCheck::UpToDate
                }
            }),
        });
        UpdateCheck {
            on: off_reason.is_none(),
            off_reason,
            install,
            last_checked: last.map(|cache| cache.checked_at.rfc3339_secs_z()),
            last_check,
        }
    }
}

/// Exchange credentials for a session: sets [`SESSION_COOKIE`] and returns the
/// account plus the CSRF token every later mutating request must echo.
///
/// The body comes in through [`ApiJson`] rather than `axum::Json` so a
/// malformed one is refused in problem+json like every other failure here: this
/// is the first request a client ever sends, and the worst moment to hand it an
/// error shape it has no parser for.
#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    tag = "auth",
    operation_id = "login",
    // Spelled out rather than taken from the rustdoc above, which is written
    // for a Rust reader and carries intra-doc links that read as noise in a
    // published document. Same on the five other handlers whose rustdoc links.
    summary = "Exchange credentials for a session.",
    description = "Sets the `fluid_session` cookie and returns the account plus \
                   the CSRF token every later mutating request must echo in \
                   `x-csrf-token`. Any session the request arrived holding is \
                   revoked first, so a planted token cannot survive a login.",
    request_body = LoginBody,
    responses(
        (
            status = 200,
            description = "Signed in. The session cookie is set and the CSRF \
                           token is in the body.",
            body = LoginResponse,
            headers(
                ("set-cookie" = String, description = "The `fluid_session` \
                 session cookie, HttpOnly and SameSite=Lax."),
                ("cache-control" = String, description = "`no-store`: this \
                 answer carries a session cookie and a CSRF token, so no cache \
                 between the server and the browser may keep it."),
            ),
        ),
        (
            status = 400,
            description = "The body is not JSON.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 401,
            description = "The name or password is wrong. One message for every \
                           way this can fail, so nothing is learned about which \
                           accounts exist.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The identity a proxy asserted names a disabled account.",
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
            description = "The body is JSON but not a login.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 429,
            description = "Too many sign-ins have failed for this name. Nothing \
                           is looked at on this path: no password is verified \
                           and no account is read, so a refusal says no more \
                           about which accounts exist than the `401` does.",
            body = ProblemDetail,
            content_type = "application/problem+json",
            headers(
                ("retry-after" = String, description = "Seconds until this name \
                 may try again. Never zero."),
            ),
        ),
        (
            status = 503,
            description = "This instance is busy checking other sign-ins and the \
                           wait for a slot ran out.",
            body = ProblemDetail,
            content_type = "application/problem+json",
            headers(
                ("retry-after" = String, description = "Seconds to wait before \
                 trying again."),
            ),
        ),
    ),
)]
pub async fn login(
    State(state): State<RestState>,
    peer: PeerAddr,
    jar: CookieJar,
    headers: HeaderMap,
    ApiJson(body): ApiJson<LoginBody>,
) -> Result<(CookieJar, NoStore, axum::Json<LoginResponse>), ApiError> {
    let key = throttle_key(&body.name);
    let throttle = state.login_throttle();
    match throttle.check(&key, Instant::now()) {
        // A request the throttle turned away is not looked at any further: no
        // argon2, no store read. The same rule the registration limiter
        // states for its own refusal.
        Verdict::Refuse(seconds) => {
            return Err(ApiError::too_many_requests(TOO_MANY_SIGN_INS).retry_after(seconds));
        }
        Verdict::Delay(delay) if !delay.is_zero() => {
            // The nap happens before and OUTSIDE the login slot. A request
            // napping on one of the four argon2 permits would be a better
            // denial of service than the one this closes.
            let Some(_permit) = throttle.try_take_sleeper() else {
                return Err(ApiError::too_many_requests(TOO_MANY_SIGN_INS)
                    .retry_after(delay.as_secs().max(1)));
            };
            tokio::time::sleep(delay).await;
        }
        Verdict::Delay(_) => {}
    }

    match authenticate(&state.auth, &state.login_slots, &body.name, &body.password).await? {
        Attempt::Signed(user) => {
            throttle.record_success(&key);
            sign_in(&state, jar, &headers, user).await
        }
        outcome => {
            throttle.record_failure(&key, Instant::now());
            // The folded name when there is an account to name, and a
            // placeholder when there is not: the wire answer is the same
            // either way, and a log is not a channel an attacker reads.
            let who: &dyn std::fmt::Display = if matches!(outcome, Attempt::WrongPassword) {
                &key
            } else {
                &"an unknown or password-less account"
            };
            tracing::warn!(
                account = %who,
                peer = ?peer.0,
                failures = throttle.failures(&key),
                "a sign-in failed"
            );
            // The failure that reaches the ceiling pauses the name: say so
            // once, here, where it is known whether the name is an account.
            // The refusals after it are answered at the door without a line.
            if let Verdict::Refuse(retry_after) = throttle.check(&key, Instant::now())
                && let Some(suppressed) = throttle.pause_line(&key)
            {
                tracing::info!(
                    account = %who,
                    peer = ?peer.0,
                    failures = throttle.failures(&key),
                    retry_after,
                    suppressed,
                    "sign-ins are paused after too many failures"
                );
            }
            // One message for every way this can fail, so the response says
            // only that the pair was wrong, never which half.
            Err(ApiError::unauthorized("the name or password is wrong"))
        }
    }
}

/// What a caller past the throttle's ceiling is told. One sentence for both
/// refusals the route can send - the escalation ceiling and the sleeper cap -
/// so neither says anything the other does not.
const TOO_MANY_SIGN_INS: &str = "too many sign-ins have failed for this name - wait and try again";

/// The key a submitted name is throttled under.
///
/// Folded the way the store folds a name, so the same account cannot be
/// attacked under two casings. A name the store would reject still gets a key:
/// it must escalate like any other, or a wrong name would be the cheap path.
/// Bounded in length on both branches, because what goes in the table is
/// whatever a stranger typed, and taken by characters rather than by bytes so
/// the cut can never land inside one.
fn throttle_key(submitted: &str) -> String {
    let folded = normalize_account_name(submitted).unwrap_or_else(|_| {
        submitted
            .chars()
            .flat_map(char::to_lowercase)
            .collect::<String>()
    });
    folded.chars().take(MAX_THROTTLE_KEY_CHARS).collect()
}

/// How much of a submitted name is kept as a throttle key.
///
/// Comfortably past any login name a person would pick, and short enough that
/// a hundred thousand of them is the few megabytes the table's own cap
/// assumes.
const MAX_THROTTLE_KEY_CHARS: usize = 64;

/// Issue a session for `user` and answer in the login shape: the cookie, the
/// `no-store` header and the account plus its CSRF token.
///
/// Shared by [`login`] and [`setup`] rather than written twice, which is what
/// makes "setup signs the caller in exactly as login does" a fact about the
/// code instead of a claim about it: the fixation rule, the cookie attributes,
/// the TTL and the response type are one definition with two callers.
async fn sign_in(
    state: &RestState,
    jar: CookieJar,
    headers: &HeaderMap,
    user: User,
) -> Result<(CookieJar, NoStore, axum::Json<LoginResponse>), ApiError> {
    let (jar, csrf) = issue_session_with_csrf(state, jar, headers, &user).await?;
    Ok((jar, no_store(), axum::Json(LoginResponse { user, csrf })))
}

/// Retire the session the caller arrived holding, issue a fresh one for
/// `user` and return the jar carrying its cookie.
///
/// The single definition of what signing in DOES, shared by the password
/// login, the first-run setup and the single sign-on callback: the fixation
/// defense, the cookie attributes and the TTL are one piece of code with three
/// callers rather than three copies that could drift. The CSRF token comes
/// back beside the jar because the two body-answering callers put it in their
/// response; the redirecting one has nowhere to put it and does not ask.
pub(super) async fn issue_session_with_csrf(
    state: &RestState,
    jar: CookieJar,
    headers: &HeaderMap,
    user: &User,
) -> Result<(CookieJar, String), ApiError> {
    // Whatever session the caller arrived holding is retired rather than left
    // live beside the new one. A session fixation attack works by planting a
    // token the victim then logs in under, so the token that was presented is
    // exactly the one that must not survive a successful login.
    // Every presented value: one that belongs to another instance on the same
    // host names no session here, so deleting it changes nothing.
    for presented in cookie_values(headers, SESSION_COOKIE) {
        state.auth.delete_session(&presented).await?;
    }
    let session = state
        .auth
        .create_session(&user.name, SESSION_TTL_SECS)
        .await?;
    let cookie = Cookie::build((SESSION_COOKIE, session.token))
        .path(state.base_path.cookie_path().to_string())
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(cookie_needs_secure(headers))
        .max_age(time::Duration::seconds(SESSION_TTL_SECS))
        .build();
    Ok((jar.add(cookie), session.csrf))
}

/// [`issue_session_with_csrf`] for a caller that redirects rather than
/// answering a body: the browser lands on the app and asks `GET /auth/me` for
/// its CSRF token, which is the only channel that route has ever handed one
/// back through.
pub(super) async fn issue_session(
    state: &RestState,
    jar: CookieJar,
    headers: &HeaderMap,
    user: &User,
) -> Result<CookieJar, ApiError> {
    let (jar, _csrf) = issue_session_with_csrf(state, jar, headers, user).await?;
    Ok(jar)
}

/// Check a password at a cost that does not depend on which account it names.
///
/// Every login attempt runs exactly one argon2id verification, whatever it
/// finds. [`AuthStore::check_password`] runs one for the two outcomes that have
/// a hash to check ([`PasswordCheck::Verified`] and [`PasswordCheck::Mismatch`])
/// and none for [`PasswordCheck::NoHash`] - an unknown name, a disabled
/// account, an account provisioned without a password - so this pays the
/// missing one itself, against a hash nobody can match.
///
/// The balance is the whole point, and it is easy to get backwards: verifying
/// on top of a real check would make a wrong password cost two verifications
/// and an unknown name one, which is the same oracle with its sign flipped.
/// `one_argon2_verification_per_login_attempt` asserts the cost rather than the
/// shape of the code, so an inversion fails the test instead of reading fine.
///
/// Chosen over a login rate limiter as the answer to THIS channel: a per-name
/// limiter hands an attacker a lockout lever against a known account, needs
/// eviction and a clock, and would still leak the difference within its own
/// window. This is stateless and closes the channel itself rather than
/// rationing access to it. [`super::login_throttle`] sits in front of this
/// rather than instead of it, and bounds a different threat - online guessing
/// against one name - which is why it is keyed on the submitted name whether
/// or not an account by that name exists: the equal cost below must not be
/// undone one layer up.
async fn authenticate(
    auth: &AuthStore,
    slots: &Semaphore,
    name: &str,
    password: &str,
) -> Result<Attempt, ApiError> {
    with_login_slot(slots, async {
        match auth.check_password(name, password).await? {
            PasswordCheck::Verified(user) => Ok(Attempt::Signed(user)),
            // A verification already ran against the stored hash.
            PasswordCheck::Mismatch => Ok(Attempt::WrongPassword),
            // Nothing was hashed, so buy the same amount of time here.
            PasswordCheck::NoHash => {
                dummy_verify(password).await?;
                Ok(Attempt::NoSuchAccount)
            }
        }
    })
    .await?
}

/// What one login attempt turned out to be.
///
/// The two failures are one answer on the wire and two in the log. Splitting
/// them here costs nothing - [`AuthStore::check_password`] already knows which
/// it was - and it is what lets the log name the account when there is one to
/// name, while an unknown name is recorded as unknown rather than written out.
/// An unknown name is most often a password typed into the name field, which
/// is precisely the string that must not reach a log file.
#[derive(Debug)]
enum Attempt {
    /// The name and the password matched an account that may sign in.
    Signed(User),
    /// An account by that name has a password, and this was not it.
    WrongPassword,
    /// No account by that name, or one with no password to check: an unknown
    /// name, a disabled account, a header-provisioned one.
    NoSuchAccount,
}

/// Run `work` holding one of the [`LOGIN_SLOTS`] password-checking permits, so
/// concurrent argon2 work queues instead of each reserving its memory at once.
///
/// Every path on this surface that hashes or verifies a password goes through
/// here, not only login: an admin creating accounts or resetting passwords
/// (see `super::users_api`) spends the same 19 MiB per operation on the same
/// blocking pool, so a second, unbounded, source of it would defeat the cap
/// rather than sit beside it. [`RestState::with_login_slot`] is how a handler
/// outside this module reaches it.
///
/// The wait for a permit is bounded, which is the difference between a memory
/// cap and a denial of service: an unbounded `acquire` let four junk logins
/// park every permit while real sign-ins queued behind them for as long as the
/// sender kept going. Past [`LOGIN_SLOT_WAIT`] a caller is told to come back
/// instead of holding a connection open indefinitely.
pub(super) async fn with_login_slot<F: Future>(
    slots: &Semaphore,
    work: F,
) -> Result<F::Output, ApiError> {
    with_login_slot_waiting(slots, LOGIN_SLOT_WAIT, work).await
}

/// How long a request waits for a password-checking permit before it is told
/// to come back. Long enough that a real queue of household sign-ins clears,
/// short enough that a parked connection is not a free way to hold one.
const LOGIN_SLOT_WAIT: Duration = Duration::from_secs(10);

/// [`with_login_slot`] with the wait as a parameter, so the refusal can be
/// tested without a test that waits ten seconds for it.
async fn with_login_slot_waiting<F: Future>(
    slots: &Semaphore,
    wait: Duration,
    work: F,
) -> Result<F::Output, ApiError> {
    let permit = tokio::time::timeout(wait, slots.acquire()).await;
    let _permit = match permit {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => {
            return Err(ApiError::internal(
                "the login limiter is closed, so this instance is shutting down",
            ));
        }
        Err(_elapsed) => {
            // A 503 rather than the throttle's 429: this one is about the
            // instance being busy, not about this caller being slowed down.
            return Err(ApiError::service_unavailable(
                "this instance is busy checking other sign-ins - try again in a moment",
            )
            .retry_after(5));
        }
    };
    Ok(work.await)
}

/// What `POST /auth/setup` takes.
///
/// [`Debug`] is written by hand rather than derived, as on `users_api`'s
/// `CreateBody`: the derived one would print the plaintext password and the
/// one-time token, and this type is one `tracing::debug!` or one `unwrap` on a
/// rejection away from a log file.
#[derive(serde::Deserialize, utoipa::ToSchema)]
#[schema(description = "The first admin. `display` is the name as typed; no \
                        email is asked for, since that is a users-screen \
                        concern. `token` is the one-time setup token `serve` \
                        prints for a non-loopback bind, and is not needed when \
                        the request comes from the machine that serves this \
                        instance.")]
pub struct SetupBody {
    /// The login name of the first admin, in any casing: the store folds it,
    /// and the name as typed becomes the display name.
    #[schema(example = "ada")]
    name: String,
    /// The password for the new account. Never stored in the clear; the store
    /// hashes it with argon2id.
    #[schema(example = "correct horse battery staple")]
    password: String,
    /// The one-time setup token, when this instance printed one. In the body
    /// rather than a header on purpose: it is a one-shot secret rather than a
    /// session credential, and a body keeps it out of the header dumps an
    /// access log or a proxy trace collects.
    #[serde(default)]
    #[schema(example = "a1b2c3d4e5f60718293a4b5c6d7e8f90")]
    token: Option<String>,
}

impl std::fmt::Debug for SetupBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupBody")
            .field("name", &self.name)
            .field("password", &"<redacted>")
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The peer address the connection was accepted from, or `None` when the
/// router was served without connection info.
///
/// Read out of the request extensions rather than through axum's
/// [`axum::extract::ConnectInfo`] extractor, which rejects when the extension
/// is absent: a missing peer address is exactly the case that must resolve to
/// "not local" rather than to an error, so it is read as an `Option` and
/// [`is_local_setup_peer`] fails closed on it.
pub struct PeerAddr(Option<std::net::SocketAddr>);

impl PeerAddr {
    /// The peer's IP address, when the router was served with connection
    /// info.
    pub(crate) fn ip(&self) -> Option<std::net::IpAddr> {
        self.0.map(|addr| addr.ip())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for PeerAddr {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<PeerAddr, Infallible> {
        Ok(PeerAddr(
            parts
                .extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|info| info.0),
        ))
    }
}

/// Create the first admin and sign them in - the browser half of first-run
/// setup, valid only while this instance has no accounts at all.
///
/// Three rules carry it, each pinned by a named test in
/// `crates/service/tests/rest/rest_setup_api.rs`:
///
/// 1. **Once any account exists this endpoint is [`gone`], permanently.** The
///    count is checked first, before locality and before the token, so a remote
///    prober learns nothing it could not read off the public `needs_setup`
///    probe. The check is not what makes the slot safe, though: the store's
///    `add_first_admin` is one conditional statement, so a setup racing another
///    setup or racing `crystalline users add` in another process cannot both
///    win, and a lost race is mapped onto the same 410 as an outright refusal.
///    410 rather than 403 because the slot really did exist and is really gone,
///    and rather than 409 because the conflict never resolves and a 409 invites
///    a retry.
/// 2. **Locality is the socket peer address, never a header.** The peer comes
///    from the connection ([`PeerAddr`]); no `Host`, `X-Forwarded-For` or
///    `Forwarded` value can GRANT it, a missing peer is not local, and a
///    forwarded-shaped header may only take locality away: a loopback peer that
///    carries one is a reverse proxy on this host relaying a browser that is
///    somewhere else entirely (see [`is_local_setup_peer`]).
/// 3. **A non-local caller needs the one-time token**, generated once per
///    `serve` process, only for a non-loopback bind, printed once at startup
///    and compared with [`constant_time_eq`]. It is never echoed into a
///    response, a detail or a later log line. An instance that holds no token
///    says so instead of pointing at one that does not exist, and only the
///    refusals that a token could fix carry the `token_required` extension
///    member the wizard keys its token field on.
///
/// CSRF: exempt by path, exactly like [`login`] and for the same reason - the
/// first account is what every session descends from, so there is nothing to
/// echo yet. The trusted-header mode needs no special case: a configured proxy
/// mints an account on its first request, which closes this endpoint anyway.
///
/// **The [`ApiJson`] extractor's `application/json` requirement is the
/// cross-origin defense for this pre-session POST, not a formality.** No CORS
/// layer exists on this surface, so no preflight can ever approve a cross-site
/// JSON body, and a cross-site form can only send
/// `application/x-www-form-urlencoded`, `text/plain` or `multipart/form-data` -
/// all three refused here with a 415. That is the same argument
/// `MeResponse::csrf` records for handing a token back at all, and it breaks
/// the moment a CORS layer is added.
///
/// Read-only instances are the one deliberate carve-out (`refuse_read_only` is
/// not called here): accounts are not content, and a read-only mirror that
/// could never be given a first admin would have its UI locked shut forever.
/// Every content and account mutation stays refused there.
#[utoipa::path(
    post,
    path = "/api/v1/auth/setup",
    tag = "auth",
    operation_id = "setup",
    summary = "Create the first admin account and sign in.",
    description = "Valid only while this instance has no accounts at all, and \
                   only for a caller on the machine that serves it or one \
                   carrying the one-time setup token `serve` prints for a \
                   non-loopback bind. Succeeds exactly once: the account is \
                   created by a single conditional insert, so a concurrent \
                   caller - another browser, or `crystalline users add` in \
                   another process - cannot also win. Success sets the \
                   `fluid_session` cookie and answers in the login shape.",
    request_body = SetupBody,
    responses(
        (
            status = 200,
            description = "The first admin was created and signed in. The \
                           session cookie is set and the CSRF token is in the \
                           body, exactly as `POST /auth/login` answers.",
            body = LoginResponse,
            headers(
                ("set-cookie" = String, description = "The `fluid_session` \
                 session cookie, HttpOnly and SameSite=Lax."),
                ("cache-control" = String, description = "`no-store`: this \
                 answer carries a session cookie and a CSRF token, so no cache \
                 between the server and the browser may keep it."),
            ),
        ),
        (
            status = 400,
            description = "The body is not JSON.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 403,
            description = "The request did not come from the machine that \
                           serves this instance and carried no setup token, or \
                           the wrong one; one message covers both, so nothing \
                           says whether a token was close. When this instance \
                           holds a token, the problem document carries the \
                           extension member `token_required: true`, which is \
                           what a client keys a token field on - an instance \
                           that has no token to enter refuses without the \
                           member, so no dead-end input is ever offered.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 410,
            description = "An account already exists, so the first-run slot is \
                           permanently gone. Checked before locality and before \
                           the token, and answered for a lost race too. 410 \
                           rather than 403 because a credential cannot change \
                           the answer, and rather than 409 because the conflict \
                           never resolves.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 415,
            description = "The body is not `application/json`. Load bearing \
                           rather than pedantic: with no CORS layer on this \
                           surface, it is what stops another origin from \
                           driving this pre-session POST with a form.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "The body is JSON but not a setup, the password is \
                           shorter than 12 characters, or the name is not one \
                           this store can key on.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn setup(
    State(state): State<RestState>,
    jar: CookieJar,
    headers: HeaderMap,
    peer: PeerAddr,
    ApiJson(body): ApiJson<SetupBody>,
) -> Result<(CookieJar, NoStore, axum::Json<LoginResponse>), ApiError> {
    // First, and before anything that costs a hash or reveals whether a token
    // would have helped.
    if state.auth.user_count().await? > 0 {
        return Err(gone());
    }
    super::check_password(&body.password)?;
    authorize_setup(&state, peer, &headers, body.token.as_deref())?;
    super::users_api::clear_name_for_new_account(&state, &body.name, true).await?;
    // The login name as typed makes the better display name, matching
    // `users_api::create`: the store folds the login name and keeps this one.
    let display = body.name.trim().to_string();
    // Under the login limiter like every other path that hashes.
    let created = state
        .with_login_slot(
            state
                .auth
                .add_first_admin(&body.name, &display, &body.password),
        )
        .await?
        .map_err(setup_store_error)?;
    if !created {
        // Somebody else - another browser, or `crystalline users add` - claimed
        // the slot between the count above and the insert. The store decided
        // it, and the answer is the one every later caller gets.
        return Err(gone());
    }
    let user = super::users_api::read_back(&state, &body.name).await?;
    sign_in(&state, jar, &headers, user).await
}

/// The forever-after refusal: the setup slot existed and is permanently gone.
fn gone() -> ApiError {
    ApiError {
        status: axum::http::StatusCode::GONE,
        title: "gone",
        detail: "this instance already has an account, so first-run setup is \
                 closed: log in instead"
            .to_string(),
        token_required: None,
        retry_after: None,
        home_url: None,
        reason: None,
        cause: None,
    }
}

/// Whether this request may create the first admin: it is local, or it carries
/// the token this process printed.
///
/// The two refusals are deliberately different documents. A caller of an
/// instance that HAS a token can act on the answer, so that one names the token
/// and carries the `token_required` member; a caller of an instance that never
/// generated one (every loopback bind) is told the truth instead, which is that
/// there is no token to find and setup has to run from the machine itself.
/// Neither ever contains the token, and a wrong token is answered exactly like
/// a missing one so the difference is not an oracle.
///
/// A blank configured token is treated as no token at all, the same rule
/// [`check_csrf`] applies to an empty expected CSRF token and for the same
/// reason: it would match the empty string a caller that sends nothing is
/// compared as, and hand first-run setup to the whole network. It is
/// unreachable as things stand - [`RestState::with_setup_token`] drops a blank
/// token on the way in, and the generator produces 32 hex characters - but a
/// check that fails open when its own input is missing is the wrong shape to
/// leave lying around, and the plan's own named follow-up (a `--setup-token`
/// flag for provisioning scripts) is one step away from making an operator's
/// empty string reachable.
fn authorize_setup(
    state: &RestState,
    peer: PeerAddr,
    headers: &HeaderMap,
    presented: Option<&str>,
) -> Result<(), ApiError> {
    if is_local_setup_peer(peer.0, headers) {
        return Ok(());
    }
    let Some(expected) = state.setup_token().filter(|token| !token.trim().is_empty()) else {
        return Err(ApiError::forbidden(
            "first-run setup is open to this instance's own machine only: run \
             it from there, or run `crystalline config set service.http \
             0.0.0.0:7411` (or bind the address you need), restart the \
             daemon and use the one-time setup token it prints",
        ));
    };
    if constant_time_eq(
        presented.unwrap_or_default().as_bytes(),
        expected.as_bytes(),
    ) {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "this request did not come from the machine that serves this instance, \
         so first-run setup needs the setup token: the one `crystalline serve` \
         printed at startup, or the one set in CRYSTALLINE_SETUP_TOKEN",
    )
    .token_required())
}

/// Whether the connection this request arrived on is a browser on the machine
/// that serves this instance.
///
/// The peer address is the authority and the only thing that can say yes: a
/// loopback peer is a process on this host, and nothing a client sends can
/// forge one. A request with no peer address at all - a router served without
/// connection info - is not local, because failing closed is the only safe
/// reading of "we do not know who this is".
///
/// Headers are then allowed to say no, and only no. A loopback peer carrying
/// `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host` or `Forwarded` is
/// a reverse proxy on this host relaying a browser that may be anywhere, which
/// is the standard container and same-host proxy shape; treating it as local
/// would hand first-run setup to the internet. Using headers this way is not a
/// hole: an attacker gains nothing by adding one, since every one of them can
/// only narrow what the peer address already allowed.
///
/// An IPv4-mapped IPv6 peer (`::ffff:127.0.0.1`, what a dual-stack listener
/// reports for an IPv4 connection) is canonicalized first, so the same machine
/// reads as the same machine whichever stack it arrived on.
fn is_local_setup_peer(peer: Option<std::net::SocketAddr>, headers: &HeaderMap) -> bool {
    let Some(peer) = peer else {
        return false;
    };
    if !peer.ip().to_canonical().is_loopback() {
        return false;
    }
    !FORWARDING_HEADERS
        .iter()
        .any(|name| headers.contains_key(*name))
}

/// The headers that say a proxy relayed this request. Any one of them makes a
/// request non-local however loopback its peer address is.
const FORWARDING_HEADERS: [&str; 4] = [
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "forwarded",
];

/// Classify a store failure from the first-admin insert. Only the name rules
/// are the caller's to fix; everything else is this server's problem.
fn setup_store_error(e: anyhow::Error) -> ApiError {
    let detail = format!("{e:#}");
    if detail.contains("a user name cannot be empty")
        || detail.contains("cannot contain whitespace")
    {
        return ApiError::unprocessable(detail);
    }
    ApiError::store_failure(e)
}

/// Revoke the session and clear its cookie. Not an error without one: a browser
/// logging out twice, or with a cookie this server has already forgotten, is
/// ordinary. Guarded by the CSRF check like any other mutating request, so
/// another origin cannot log a user out.
#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    tag = "auth",
    operation_id = "logout",
    responses(
        (
            status = 200,
            description = "Signed out, whether or not there was a session to \
                           revoke.",
            body = LogoutResponse,
            headers(
                ("set-cookie" = String, description = "Clears the \
                 `fluid_session` cookie."),
                ("cache-control" = String, description = "`no-store`: this \
                 answer clears the session cookie, so no cache between the \
                 server and the browser may keep it."),
            ),
        ),
        (
            status = 403,
            description = "The identity did not echo its CSRF token, or carries \
                           none yet and must call `/auth/me` first, or the \
                           identity a proxy asserted names a disabled account.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn logout(
    State(state): State<RestState>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Result<(CookieJar, NoStore, axum::Json<LogoutResponse>), ApiError> {
    // Every presented value, for the reason `cookie_values` gives: a value of
    // another instance names no session here.
    for presented in cookie_values(&headers, SESSION_COOKIE) {
        state.auth.delete_session(&presented).await?;
    }
    // The removal has to carry the same path the cookie was set with (the
    // base path), or the browser keeps the original and only shadows it.
    let removal = Cookie::build(SESSION_COOKIE)
        .path(state.base_path.cookie_path().to_string())
        .build();
    Ok((
        jar.remove(removal),
        no_store(),
        axum::Json(LogoutResponse { ok: true }),
    ))
}

/// The capability probe a client calls before anything else: who it is, whether
/// it is being served anonymously, whether this instance refuses content
/// mutations, whether it has any accounts at all, whether this session may
/// drive the share surfaces, and which server version it is talking to, so a
/// mismatched UI can say so instead of failing later.
///
/// Answers without an identity on purpose. `user: null, anonymous: false` is
/// what tells a browser to show a login form; `anonymous: true` tells it to
/// browse instead; `needs_setup: true` tells it to draw the first-run wizard
/// over the login form instead (see [`setup`]).
///
/// It also issues and reissues the session's CSRF token, which is the only way
/// a reloaded browser gets it back and the only way a header-mode identity -
/// trusted-header or forward-auth - ever gets one: see `MeResponse::csrf`.
#[utoipa::path(
    get,
    path = "/api/v1/auth/me",
    tag = "auth",
    operation_id = "get_me",
    description = "Who the caller is, whether it is being served anonymously, \
                   whether this instance refuses content mutations, whether it \
                   has no accounts yet and so still needs its first admin \
                   (`needs_setup`, which is what opens `POST /auth/setup`), \
                   whether this session may drive the share surfaces \
                   (`can_share`: an admin always, an editor when \
                   `github.share_identity` is `personal`, the default with a GitHub App), and \
                   which server version it is talking to, and, for an \
                   admin only, a newer release the server's update check \
                   found (`update_available`) and whether that check is on, \
                   why it is off and when it last ran (`update_check`). Also issues the CSRF token \
                   every later mutating request must echo in `x-csrf-token`: a \
                   cookie session has its token reissued here, and an \
                   identity a proxy asserts (`auth.trusted_header` or \
                   `auth.proxy_headers`) is minted a session on the first \
                   call, which is the only way those modes obtain a token.",
    responses(
        (
            status = 200,
            description = "Who the caller is and what this instance allows. \
                           Answered without an identity too, which is how a \
                           client learns it has to log in.",
            body = MeResponse,
            headers(
                ("set-cookie" = String, description = "The `fluid_session` \
                 session cookie, HttpOnly and SameSite=Lax. Set only when this \
                 call issues a session, which is the first call from an \
                 identity a proxy asserted (`auth.trusted_header` or \
                 `auth.proxy_headers`) whose account holds none; a later \
                 probe reuses that session and sets no cookie."),
                ("cache-control" = String, description = "`no-store`. Always \
                 set: this answer names the caller and carries their CSRF \
                 token, and a shared cache is allowed to store a GET 200 \
                 heuristically, which behind an SSO proxy would hand the next \
                 user the previous one's identity."),
            ),
        ),
        (
            status = 403,
            description = "The identity a proxy asserted names a disabled \
                           account, or its headers arrived in a shape this \
                           instance will not believe. The guard resolves \
                           identity ahead of routing, so this answer reaches \
                           even the paths that are served without one.",
            body = ProblemDetail,
            content_type = "application/problem+json",
        ),
    ),
)]
pub async fn me(
    State(state): State<RestState>,
    jar: CookieJar,
    headers: HeaderMap,
    identity: Identity,
) -> Result<(CookieJar, NoStore, axum::Json<MeResponse>), ApiError> {
    let mut jar = jar;
    let mut csrf = identity.csrf.clone();
    // A cookie that is not this identity's own session is retired here, the
    // same fixation rule login applies: a token planted on the victim must not
    // survive the call that hands them a working one. Judged on who the cookie
    // belongs to rather than on whether a token was resolved, because since the
    // trusted-header path reads its token by identity, an account holding any
    // live session arrives with `csrf` already set - and a foreign cookie
    // presented beside the header would otherwise be left live.
    if let Some(user) = &identity.user {
        for presented in cookie_values(&headers, SESSION_COOKIE) {
            let owner = state.auth.session_owner(&presented).await?;
            if owner.as_deref() != Some(user.name.as_str()) {
                state.auth.delete_session(&presented).await?;
            }
        }
    }
    // A trusted-header identity arrives with an account and no session (a
    // cookie session always carries its token). Ensure one here: this probe is
    // what a client opens on, so it is where the token belongs - for the
    // trusted-header mode exactly as for a reloaded cookie session.
    if csrf.is_none()
        && let Some(user) = &identity.user
    {
        // Reuse before minting. A probe that issued a session every time would
        // add a row per call for a client that keeps no cookie, and would hand
        // two tabs opening at once two different tokens; `ensure_session` does
        // the check and the insert in one transaction, so the second probe of a
        // race sees the first's session instead of racing it. A reused session
        // sets no cookie because there is no unhashed token left to put in one
        // - `resolve` reads this mode's token by identity for that reason.
        let mint = state
            .auth
            .ensure_session(&user.name, SESSION_TTL_SECS)
            .await?;
        csrf = Some(mint.csrf().to_string());
        if let SessionMint::Created(session) = mint {
            let cookie = Cookie::build((SESSION_COOKIE, session.token))
                .path(state.base_path.cookie_path().to_string())
                .http_only(true)
                .same_site(SameSite::Lax)
                .secure(cookie_needs_secure(&headers))
                .max_age(time::Duration::seconds(SESSION_TTL_SECS))
                .build();
            jar = jar.add(cookie);
        }
    }
    // Read before the identity is taken apart below, and read LIVE rather than
    // captured at start: `share_identity` is a setting an admin can flip
    // through `configure`, and the next probe is what tells an editor's browser
    // the surfaces just opened to them.
    let can_share = identity
        .may_share(state.engine.share_identity_mode())
        .is_ok()
        // A refused App refuses every share of a person. An admin keeps the
        // surface, because that is where the App's reason is read and fixed.
        && (identity.require_admin().is_ok() || !state.engine.github_app_refuses_shares());
    // An admin alone is told about an update and the state of the check: the
    // admin routes' own check, with no other exception, since only someone
    // who can run a command on the server can act on it.
    let (update_available, update_check) = if identity.require_admin().is_ok() {
        state.update_news()
    } else {
        (None, None)
    };
    Ok((
        jar,
        no_store(),
        axum::Json(MeResponse {
            user: identity.user,
            csrf,
            anonymous: identity.anonymous,
            read_only: state.engine.read_only(),
            needs_setup: state.auth.user_count().await? == 0,
            // The share routes' own predicate, asked rather than re-derived:
            // one rule decides what they serve and what a client draws.
            // Resolved off `identity` before it is moved into `user` above.
            can_share,
            // Whether the OAuth surface actually came up at startup, read off
            // the same `Option` the routes themselves are gated on rather than
            // re-reading `auth.oauth` from live config: this is the setting as
            // it stood when this daemon started, not what a config file says
            // right now, which is what "serves OAuth" has to mean here.
            oauth: state.oauth.is_some(),
            version: crystalline_core::VERSION,
            update_available,
            update_check,
        }),
    ))
}

/// Whether the session cookie is marked `Secure`, which is to say: is there any
/// sign this request did not come straight from a browser on this machine?
///
/// The flag is dropped only when both signals agree that it is local. `Host`
/// rather than the peer address, because behind a reverse proxy the peer is the
/// proxy - usually loopback itself - while the browser is remote and on TLS,
/// and that is the one case where a missing `Secure` matters; `Host` is what
/// the browser asked for, so it stays right on both sides of a proxy. But
/// `Host` alone is not enough either: nginx's default when `proxy_set_header
/// Host` is left unconfigured is `Host $proxy_host`, literally the upstream's
/// `127.0.0.1:port`, so a plain `proxy_pass` in front of TLS would look local
/// and hand out a cookie that a downgrade could then read. A forwarded-protocol
/// header saying `https` therefore overrides the `Host` reading outright.
///
/// A request with no `Host` is treated as remote: HTTP/1.1 requires the header,
/// so its absence is not a local browser.
pub(super) fn cookie_needs_secure(headers: &HeaderMap) -> bool {
    forwarded_https(headers) || !is_loopback_request(headers)
}

/// Whether a proxy in front of this instance says it terminated TLS, by either
/// the de-facto `X-Forwarded-Proto` or RFC 7239's `Forwarded: proto=`.
///
/// Any `proto=https` anywhere in the chain counts. The error that matters here
/// is dropping `Secure` from a cookie that travels over the internet, so an
/// ambiguous header resolves towards setting the flag.
pub(super) fn forwarded_https(headers: &HeaderMap) -> bool {
    let x_forwarded = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        // A chain of proxies appends, so the first element is the one that
        // spoke to the client.
        .and_then(|v| v.split(',').next())
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"));
    x_forwarded
        || headers
            .get(header::FORWARDED)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|raw| {
                raw.split([',', ';']).any(|part| {
                    part.split_once('=').is_some_and(|(key, value)| {
                        key.trim().eq_ignore_ascii_case("proto")
                            && value.trim().trim_matches('"').eq_ignore_ascii_case("https")
                    })
                })
            })
}

/// The origin this request says it arrived at: scheme, host and port, no path
/// and no trailing slash.
///
/// Not a fact about the process - a fact about how the caller got here. Two
/// surfaces rest on it and both need the same answer. The single sign-on
/// callback address is built from it ([`super::oidc`]'s `absolute_url`), and it
/// has to be registered with the provider in exactly the spelling the token
/// exchange later repeats. And it is the OAuth resource identifier
/// ([`super::OriginRule`]): the audience an access token is minted for and
/// checked against, so a token minted for another deployment of this server
/// cannot be replayed at this one.
///
/// The `Host` is untrusted input that ends up inside a url, so it is refused
/// unless it is a bare host with an optional port. A browser sends the real
/// host, so this only ever refuses a hand-made request - but a value that could
/// open a path, a query or a userinfo component is not one to interpolate.
///
/// The scheme follows the same rule the session cookie's `Secure` flag does
/// ([`cookie_needs_secure`]): a forwarded `https` anywhere in the chain, or any
/// `Host` that is not loopback, means this instance is reached over TLS. The
/// two agreeing is deliberate - an instance that thought itself public enough
/// to protect a cookie and private enough to publish an `http` address would be
/// wrong about one of them.
pub(crate) fn request_origin(headers: &HeaderMap) -> Result<String, ApiError> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "this request carries no Host header, so the address this instance was reached \
                 at cannot be worked out",
            )
        })?;
    if !super::oidc::host_is_well_formed(host) {
        return Err(ApiError::bad_request(
            "this request's Host header is not a host name or address with an optional port, so \
             the address this instance was reached at cannot be worked out",
        ));
    }
    let scheme = if forwarded_https(headers) || !is_loopback_request(headers) {
        "https"
    } else {
        "http"
    };
    Ok(format!("{scheme}://{host}"))
}

/// Whether the `Host` the client asked for names this machine.
pub(super) fn is_loopback_request(headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(host_is_loopback)
}

/// `localhost` or a loopback IP literal, with or without a port.
pub(super) fn host_is_loopback(host: &str) -> bool {
    let host = host.trim();
    let bare = if let Some(rest) = host.strip_prefix('[') {
        // A bracketed IPv6 literal, `[::1]:8080`.
        rest.split(']').next().unwrap_or_default()
    } else if host.matches(':').count() > 1 {
        // An unbracketed IPv6 literal: no port can be attached to one.
        host
    } else {
        host.split(':').next().unwrap_or_default()
    };
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The `Cache-Control` header the auth endpoints answer with, as a type a
/// handler can name in its return position.
pub type NoStore = [(HeaderName, &'static str); 1];

/// `Cache-Control: no-store`, for every response that carries a CSRF token or a
/// `Set-Cookie`.
///
/// Not decoration. `GET /auth/me` is a 200 answer to a GET with no explicit
/// freshness information, which is exactly the shape a shared cache is allowed
/// to store and reuse on a heuristic; and the trusted-header mode puts a reverse
/// proxy in front of this surface by definition, which is the one place such a
/// cache is likely to be. A cached probe would hand the next user through that
/// proxy the previous one's identity, CSRF token and session cookie. Login and
/// logout carry the same material and are marked the same way: a POST response
/// is only cacheable with explicit freshness information, so it is defence in
/// depth there rather than a hole being closed, but a reader should not have to
/// work out which of the three was safe.
///
/// `pub(super)` because one route outside this module answers with material of
/// the same class: `POST /me/mcp-tokens` and its rotate sibling hand back a
/// live bearer credential (see [`super::mcp_tokens`]).
pub(super) fn no_store() -> NoStore {
    [(header::CACHE_CONTROL, "no-store")]
}

/// The shared login limiter a [`RestState`] is built with.
pub(super) fn login_slots() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(LOGIN_SLOTS))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::auth_store;
    use super::*;
    use crate::overlay::EnvOverlay;
    use crate::settings::{apply, change_note, oauth_effective, unset};

    #[test]
    fn a_found_release_without_the_servers_own_version_gives_no_result() {
        use crystalline_core::time::Stamp;
        use crystalline_core::update::{
            CheckOutcome, CheckState, InstallMethod, UPDATE_CACHE_FORMAT, UpdateCache, UpdateFacts,
        };
        let checked_at = Stamp::from_ymd_hms(2026, 11, 18, 9, 0, 0).unwrap();
        let facts = UpdateFacts {
            method: InstallMethod::Homebrew,
            official: true,
            refusal: None,
            check: CheckState::On,
            cache: Some(UpdateCache {
                v: UPDATE_CACHE_FORMAT,
                checked_at,
                outcome: CheckOutcome::Release {
                    version: "v99.0.0".to_string(),
                    published_at: None,
                    first_seen: checked_at,
                },
                etag: None,
                last_release: None,
            }),
        };
        let unknown = UpdateCheck::from_facts(&facts, None);
        assert!(unknown.on);
        assert_eq!(unknown.last_check, None);
        assert_eq!(
            unknown.last_checked.as_deref(),
            Some("2026-11-18T09:00:00Z")
        );
        let older = crystalline_core::version::Precedence::parse("0.1.0").unwrap();
        let known = UpdateCheck::from_facts(&facts, Some(&older));
        assert_eq!(known.last_check, Some(UpdateLastCheck::Newer));
    }

    #[test]
    fn cookie_values_lists_every_value_of_a_name_in_header_order() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            "fluid_session=mine; theme=dark; fluid_session=other"
                .parse()
                .unwrap(),
        );
        headers.append(header::COOKIE, "fluid_session=third".parse().unwrap());
        assert_eq!(
            cookie_values(&headers, SESSION_COOKIE),
            ["mine", "other", "third"]
        );
        let mut root = HeaderMap::new();
        root.insert(header::COOKIE, "fluid_session=only".parse().unwrap());
        assert_eq!(cookie_values(&root, SESSION_COOKIE), ["only"]);
        assert!(cookie_values(&HeaderMap::new(), SESSION_COOKIE).is_empty());
    }

    async fn store() -> (tempfile::TempDir, AuthStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::open(&dir.path().join("web-auth.db"))
            .await
            .unwrap();
        (dir, store)
    }

    fn header_map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(HeaderName::try_from(*name).unwrap(), value.parse().unwrap());
        }
        headers
    }

    /// The enumeration closure, asserted as the property that matters: a login
    /// attempt costs exactly one argon2 verification wherever it lands.
    ///
    /// Counting only the *dummy* verifications would pass just as happily on a
    /// version that runs the dummy on top of a real check, which costs an
    /// existing account two and an unknown one - the same oracle, inverted.
    /// Counting every verification is what pins the balance.
    ///
    /// The counting runs inside a task-local scope, so the verifications a
    /// sibling test is running in the same process at the same moment (plain
    /// `cargo test` runs them as threads) never land in this test's total.
    #[tokio::test]
    async fn one_argon2_verification_per_login_attempt() {
        auth_store::VERIFICATIONS
            .scope(std::cell::Cell::new(0), async {
                let (_dir, store) = store().await;
                store
                    .add_user("ada", "Ada", None, Role::Editor, "s3cret")
                    .await
                    .unwrap();
                // Provisioned by a trusted header, so it has no password at all.
                store
                    .ensure_user("bob", Role::Viewer, usize::MAX)
                    .await
                    .unwrap();
                store
                    .add_user("cyd", "Cyd", None, Role::Editor, "pw")
                    .await
                    .unwrap();
                store.set_disabled("cyd", true).await.unwrap();
                let slots = Semaphore::new(LOGIN_SLOTS);

                // An unknown name, a passwordless account, a disabled account, a
                // name that will not normalize, a wrong password, and the right
                // one.
                for (name, password, expected) in [
                    ("ghost", "s3cret", None),
                    ("bob", "", None),
                    ("cyd", "pw", None),
                    ("   ", "s3cret", None),
                    ("ada", "wrong", None),
                    ("AdA", "s3cret", Some("ada")),
                ] {
                    let before = auth_store::VERIFICATIONS.with(|count| count.get());
                    let got = authenticate(&store, &slots, name, password).await.unwrap();
                    let signed = match got {
                        Attempt::Signed(user) => Some(user.name),
                        Attempt::WrongPassword | Attempt::NoSuchAccount => None,
                    };
                    assert_eq!(signed.as_deref(), expected, "wrong outcome for {name:?}");
                    assert_eq!(
                        auth_store::VERIFICATIONS.with(|count| count.get()) - before,
                        1,
                        "logging in as {name:?} must cost exactly one verification, \
                         or how long it takes says which kind of miss it was"
                    );
                }
            })
            .await;
    }

    /// **A caller does not queue forever for a password verification.**
    ///
    /// [`LOGIN_SLOTS`] is a memory cap, not a rate limit, and its `acquire`
    /// waited without a bound: four junk logins could park every permit and
    /// real sign-ins queued behind them for as long as the attacker kept
    /// sending. The wait is driven short here rather than at its real ten
    /// seconds, which is the only reason the inner function takes it.
    #[tokio::test]
    async fn a_full_login_queue_refuses_rather_than_hanging() {
        let slots = Semaphore::new(1);
        let held = slots.acquire().await.unwrap();
        let refused = with_login_slot_waiting(&slots, Duration::from_millis(50), async {})
            .await
            .expect_err("a full queue answers rather than waiting");
        assert_eq!(refused.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            refused.retry_after,
            Some(5),
            "the refusal says when to come back"
        );
        drop(held);
        // And the permit is takeable again the moment it is handed back.
        with_login_slot_waiting(&slots, Duration::from_millis(50), async {})
            .await
            .expect("the freed permit is served");
    }

    /// The memory cap: however many logins arrive at once, only [`LOGIN_SLOTS`]
    /// of them hold argon2's working memory at a time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn login_slots_cap_concurrent_password_work() {
        let slots = Arc::new(Semaphore::new(LOGIN_SLOTS));
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut tasks = Vec::new();
        for _ in 0..32 {
            let (slots, live, peak) = (slots.clone(), live.clone(), peak.clone());
            tasks.push(tokio::spawn(async move {
                with_login_slot(&slots, async {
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
            "at most {LOGIN_SLOTS} verifications may run at once, saw {peak}"
        );
        assert!(peak > 1, "the limiter must not serialize every login");
    }

    #[test]
    fn a_trusted_header_name_is_validated_at_startup() {
        let mut config = GlobalConfig::default();
        assert!(
            AuthCfg::resolve(&config, &config.auth_mcp_configured())
                .unwrap()
                .trusted_header
                .is_none()
        );
        assert!(
            !AuthCfg::resolve(&config, &config.auth_mcp_configured())
                .unwrap()
                .anonymous
        );
        assert_eq!(
            AuthCfg::resolve(&config, &config.auth_mcp_configured())
                .unwrap()
                .max_users,
            crystalline_core::config::DEFAULT_MAX_USERS,
            "an absent auth.max_users resolves to the default cap"
        );

        config.auth = Some(crystalline_core::config::AuthConfig {
            trusted_header: Some("Remote-User".to_string()),
            proxy_headers: None,
            anonymous: Some(true),
            mcp: None,
            oauth: None,
            max_users: Some(5),
            oidc: None,
            login: None,
            invites: None,
        });
        let cfg = AuthCfg::resolve(&config, &config.auth_mcp_configured()).unwrap();
        assert_eq!(cfg.trusted_header.unwrap().as_str(), "remote-user");
        assert!(cfg.anonymous);
        assert_eq!(cfg.max_users, 5);

        config.auth = Some(crystalline_core::config::AuthConfig {
            trusted_header: Some("not a header".to_string()),
            proxy_headers: None,
            anonymous: None,
            mcp: None,
            oauth: None,
            max_users: None,
            oidc: None,
            login: None,
            invites: None,
        });
        let err = AuthCfg::resolve(&config, &config.auth_mcp_configured())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("auth.trusted_header"),
            "the startup error must name the setting, got: {err}"
        );
    }

    #[test]
    fn the_proxy_header_mode_is_off_until_it_is_turned_on() {
        let config = GlobalConfig::default();
        let cfg = AuthCfg::resolve(&config, &config.auth_mcp_configured()).unwrap();
        assert!(
            !cfg.proxy_headers,
            "trust-the-proxy is opt in: a fresh install believes no Remote-* header"
        );
        assert_eq!(
            cfg.proxy_role,
            crate::DEFAULT_OIDC_ROLE,
            "and provisions at the least privileged role"
        );
    }

    #[test]
    fn the_proxy_header_role_follows_the_configured_default() {
        let mut config = GlobalConfig::default();
        crate::settings::apply(&mut config, "auth.proxy_headers", "true").unwrap();
        crate::settings::apply(&mut config, "auth.oidc.default_role", "editor").unwrap();
        let cfg = AuthCfg::resolve(&config, &config.auth_mcp_configured()).unwrap();
        assert!(cfg.proxy_headers);
        assert_eq!(cfg.proxy_role, Role::Editor);
    }

    #[test]
    fn both_header_modes_together_refuse_startup() {
        let mut config = GlobalConfig::default();
        crate::settings::apply(&mut config, "auth.trusted_header", "X-Auth-User").unwrap();
        crate::settings::apply(&mut config, "auth.proxy_headers", "true").unwrap();
        let err = AuthCfg::resolve(&config, &config.auth_mcp_configured())
            .unwrap_err()
            .to_string();
        assert!(err.contains("pick one"), "{err}");
        assert!(
            err.contains("auth.trusted_header") && err.contains("auth.proxy_headers"),
            "the refusal names both settings so the operator knows what to drop: {err}"
        );
    }

    /// A `User` as the store hands one back, for the pure helpers below.
    fn stored_user(display: &str, email: Option<&str>) -> User {
        User {
            name: "ada".to_string(),
            display: display.to_string(),
            email: email.map(str::to_string),
            role: Role::Viewer,
            disabled: false,
            last_seen: None,
            reflection: auth_store::ReflectionLevel::Default,
            sign_in: None,
            github_linked: None,
        }
    }

    #[test]
    fn an_unchanged_address_asks_for_no_write() {
        let user = stored_user("Ada Lovelace", Some("ada@example.test"));
        assert!(
            email_update(&user, Some("ada@example.test")).is_none(),
            "every request carries the headers, so an unchanged address must not write"
        );
        assert!(
            email_update(&user, None).is_none(),
            "an absent header asks for nothing"
        );
        assert!(
            email_update(&user, Some("  ada@example.test  ")).is_none(),
            "and neither does one that only differs by the whitespace around it"
        );
    }

    #[test]
    fn a_changed_address_asks_for_a_write() {
        let user = stored_user("Ada Lovelace", Some("ada@example.test"));
        assert_eq!(
            email_update(&user, Some("ada@contoso.test")),
            Some("ada@contoso.test"),
        );
        let unnamed = stored_user("ada", None);
        assert_eq!(
            email_update(&unnamed, Some("ada@example.test")),
            Some("ada@example.test"),
            "an account with no address stored takes the one the proxy sends"
        );
    }

    #[test]
    fn a_forwarded_name_is_derived_the_way_a_sign_ons_is() {
        use super::super::oidc::FALLBACK_ACCOUNT_NAME;
        // Addressable: nothing a path or a query would read as structure.
        assert_eq!(desired_account_name("ada/../bob"), "ada-..-bob");
        assert_eq!(desired_account_name("ada"), "ada");
        // Bounded: a header value is not a name budget.
        assert_eq!(desired_account_name(&"l".repeat(200)).chars().count(), 60);
        // A value with nothing name-shaped left in it still gets a name, and
        // it is this path's own: an account that arrived through a proxy never
        // met a sign-on provider, and the user list is read by a person.
        assert_eq!(desired_account_name("!!!"), PROXY_FALLBACK_ACCOUNT_NAME);
        assert_ne!(PROXY_FALLBACK_ACCOUNT_NAME, FALLBACK_ACCOUNT_NAME);
    }

    #[test]
    fn forwarded_groups_are_parsed_and_go_no_further() {
        assert_eq!(
            forwarded_groups("eng, ops ,,admins"),
            vec!["eng".to_string(), "ops".to_string(), "admins".to_string()],
            "the parse exists so claim mapping can slot in later"
        );
        assert!(forwarded_groups("  ,, ").is_empty());
    }

    /// A list header may arrive as one line or as one line per element, and
    /// both mean the same list. The duplicate refusal the other three headers
    /// carry would refuse a proxy for spelling it the second way, which is not
    /// a fault, so `Remote-Groups` is read as multi-valued instead.
    #[test]
    fn remote_groups_may_arrive_once_per_group() {
        let mut headers = HeaderMap::new();
        headers.append(REMOTE_GROUPS_HEADER, "eng".parse().unwrap());
        headers.append(REMOTE_GROUPS_HEADER, "ops, admins".parse().unwrap());
        assert_eq!(
            forwarded_group_list(&headers),
            vec!["eng".to_string(), "ops".to_string(), "admins".to_string()],
            "repeated lines and a comma list are one list"
        );
        // The single-valued headers are unchanged, and the refusal now names
        // which one arrived twice.
        let mut headers = HeaderMap::new();
        headers.append(REMOTE_USER_HEADER, "ada".parse().unwrap());
        headers.append(REMOTE_USER_HEADER, "bob".parse().unwrap());
        let err = forwarded_header(&headers, REMOTE_USER_HEADER).unwrap_err();
        assert!(
            err.detail.contains(REMOTE_USER_HEADER),
            "the refusal names the header: {}",
            err.detail
        );
    }

    #[test]
    fn only_loopback_hosts_leave_the_cookie_usable_over_plain_http() {
        for host in [
            "localhost",
            "localhost:8765",
            "127.0.0.1:8765",
            "[::1]:80",
            "::1",
            "127.0.0.2",
        ] {
            assert!(host_is_loopback(host), "{host} is loopback");
        }
        for host in [
            "example.com",
            "example.com:8765",
            "10.0.0.4:8765",
            "[2001:db8::1]:80",
            "",
        ] {
            assert!(!host_is_loopback(host), "{host} is not loopback");
        }
        assert!(is_loopback_request(&header_map(&[("host", "localhost:1")])));
        assert!(!is_loopback_request(&header_map(&[(
            "host",
            "example.com"
        )])));
        assert!(
            !is_loopback_request(&HeaderMap::new()),
            "a request with no Host is treated as remote"
        );
    }

    /// The `Secure` decision, including the case that makes `Host` alone
    /// insufficient: nginx's default for `proxy_pass` is `Host $proxy_host`,
    /// which rewrites the header to the upstream's own `127.0.0.1:port`, so a
    /// TLS deployment behind a stock config looks local. A forwarded-protocol
    /// header overrides that reading; only both signals together drop the flag.
    #[test]
    fn a_forwarded_https_hop_marks_the_cookie_secure_whatever_the_host_says() {
        let secure = |pairs: &[(&str, &str)]| cookie_needs_secure(&header_map(pairs));

        // Genuinely local: the one shape that may drop the flag.
        assert!(!secure(&[("host", "localhost:8765")]));
        assert!(!secure(&[("host", "127.0.0.1:8765")]));
        assert!(!secure(&[
            ("host", "127.0.0.1:8765"),
            ("x-forwarded-proto", "http")
        ]));
        assert!(!secure(&[
            ("host", "localhost"),
            ("forwarded", "for=192.0.2.1;proto=http")
        ]));

        // The stock-nginx shape: Host says loopback, the proxy says TLS.
        assert!(secure(&[
            ("host", "127.0.0.1:8765"),
            ("x-forwarded-proto", "https")
        ]));
        assert!(secure(&[
            ("host", "127.0.0.1:8765"),
            ("x-forwarded-proto", "HTTPS")
        ]));
        // A chain of proxies appends, so the client-facing hop comes first.
        assert!(secure(&[
            ("host", "localhost"),
            ("x-forwarded-proto", "https, http")
        ]));
        // RFC 7239 spelling, with and without the optional quotes.
        assert!(secure(&[
            ("host", "localhost"),
            ("forwarded", "for=192.0.2.1;proto=https;by=203.0.113.4")
        ]));
        assert!(secure(&[
            ("host", "localhost"),
            ("forwarded", "proto=\"https\"")
        ]));
        assert!(!secure(&[
            ("host", "localhost"),
            ("forwarded", "for=192.0.2.1")
        ]));

        // Not local at all: the flag is set with or without a proxy header.
        assert!(secure(&[("host", "example.com")]));
        assert!(secure(&[]), "no Host at all is treated as remote");
    }

    #[test]
    fn the_guards_separate_missing_identity_from_insufficient_role() {
        let account = |role| Identity {
            user: Some(User {
                name: "ada".to_string(),
                display: "Ada".to_string(),
                email: None,
                role,
                disabled: false,
                last_seen: None,
                reflection: auth_store::ReflectionLevel::Default,
                sign_in: None,
                github_linked: None,
            }),
            csrf: None,
            anonymous: false,
        };

        let admin = account(Role::Admin);
        assert_eq!(admin.require_viewer().unwrap().name(), "ada");
        assert_eq!(admin.require_admin().unwrap().role(), Role::Admin);

        let viewer = account(Role::Viewer);
        assert!(viewer.require_viewer().is_ok());
        assert_eq!(
            viewer.require_admin().unwrap_err().status,
            axum::http::StatusCode::FORBIDDEN,
            "an authenticated account that is not privileged enough is forbidden"
        );

        let anonymous = Identity {
            anonymous: true,
            ..Identity::default()
        };
        assert!(matches!(
            anonymous.require_viewer().unwrap(),
            Caller::Anonymous
        ));
        assert_eq!(anonymous.require_viewer().unwrap().role(), Role::Viewer);
        assert_eq!(
            anonymous.require_admin().unwrap_err().status,
            axum::http::StatusCode::UNAUTHORIZED,
            "the anonymous viewer is told to log in, not that it is forbidden"
        );

        let nobody = Identity::default();
        assert_eq!(
            nobody.require_viewer().unwrap_err().status,
            axum::http::StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            nobody.require_admin().unwrap_err().status,
            axum::http::StatusCode::UNAUTHORIZED
        );
    }

    /// Invariant 2, at the unit the integration suite cannot reach: a loopback
    /// test socket can never present a genuinely remote peer, so the remote and
    /// the missing-peer legs live here.
    #[test]
    fn locality_is_the_peer_and_forwarding_headers_only_take_it_away() {
        let peer = |raw: &str| Some(raw.parse::<std::net::SocketAddr>().unwrap());
        let local = |p, pairs: &[(&str, &str)]| is_local_setup_peer(p, &header_map(pairs));

        // The peer address is the only thing that can say yes.
        assert!(local(peer("127.0.0.1:51234"), &[]));
        assert!(local(peer("[::1]:51234"), &[]));
        assert!(
            local(peer("[::ffff:127.0.0.1]:51234"), &[]),
            "a dual-stack listener reports an IPv4 connection this way"
        );
        assert!(!local(peer("192.168.1.5:51234"), &[]));
        assert!(!local(peer("[2001:db8::1]:51234"), &[]));
        assert!(
            !local(None, &[]),
            "no peer address at all is not local: this fails closed"
        );

        // No header can grant it.
        assert!(!local(
            peer("203.0.113.9:443"),
            &[("host", "localhost"), ("x-forwarded-for", "127.0.0.1")]
        ));

        // And every forwarding header takes it away from a loopback peer: that
        // is a proxy on this host relaying a browser that is somewhere else.
        for (name, value) in [
            ("x-forwarded-for", "203.0.113.9"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "crystalline.example"),
            ("forwarded", "for=203.0.113.9"),
        ] {
            assert!(
                !local(peer("127.0.0.1:51234"), &[(name, value)]),
                "{name} means this request was relayed"
            );
        }
        // An unrelated header changes nothing.
        assert!(local(
            peer("127.0.0.1:51234"),
            &[("host", "localhost:7411")]
        ));
    }

    #[test]
    fn constant_time_eq_matches_ordinary_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"", b"a"));
    }

    /// The settled CSRF rule, one for every identity mode: safe methods and
    /// login pass; an unsafe request from ANY identity with an account behind it
    /// must echo a valid token - a session that has one, and a trusted-header
    /// identity that has not yet been minted one (csrf: None) is refused
    /// outright, told to call /auth/me. Only the identities with no account
    /// (nobody, the anonymous viewer) pass through, because they cannot reach a
    /// write at all: require_editor refuses them before any handler runs.
    #[test]
    fn unsafe_methods_require_the_token_of_any_account_bearing_identity() {
        let request = |method: &str, path: &str, csrf: Option<&str>| {
            let mut builder = Request::builder().method(method).uri(path);
            if let Some(csrf) = csrf {
                builder = builder.header(CSRF_HEADER, csrf);
            }
            builder.body(axum::body::Body::empty()).unwrap()
        };
        let account = |csrf: Option<&str>| Identity {
            user: Some(User {
                name: "ada".to_string(),
                display: "Ada".to_string(),
                email: None,
                role: Role::Admin,
                disabled: false,
                last_seen: None,
                reflection: auth_store::ReflectionLevel::Default,
                sign_in: None,
                github_linked: None,
            }),
            csrf: csrf.map(str::to_string),
            anonymous: false,
        };

        // A session with a token: the double-submit check as before.
        let session = account(Some("tok"));
        assert!(check_csrf(&session, &request("GET", "/domains", None)).is_ok());
        assert!(check_csrf(&session, &request("HEAD", "/domains", None)).is_ok());
        assert!(check_csrf(&session, &request("POST", LOGIN_PATH, None)).is_ok());
        assert!(check_csrf(&session, &request("POST", "/auth/logout", Some("tok"))).is_ok());
        for csrf in [None, Some(""), Some("wrong"), Some("tok ")] {
            assert!(check_csrf(&session, &request("POST", "/auth/logout", csrf)).is_err());
        }
        // Every unsafe method, not only the one the loop above spells out.
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            assert!(check_csrf(&session, &request(method, "/auth/logout", None)).is_err());
        }

        // The settlement: an account WITHOUT a token (a trusted-header identity
        // that has not called /auth/me yet) is refused on unsafe methods rather
        // than waved through on request-shape arguments.
        let tokenless_account = account(None);
        assert!(check_csrf(&tokenless_account, &request("GET", "/domains", None)).is_ok());
        let err = check_csrf(&tokenless_account, &request("POST", "/users", None)).unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        assert!(
            err.detail.contains("/auth/me"),
            "told where the token comes from: {}",
            err.detail
        );

        // No account: nothing to ride. Logout with a forgotten cookie stays a
        // no-op success, and every data route 401s at the role guard anyway.
        let nobody = Identity::default();
        assert!(check_csrf(&nobody, &request("POST", "/auth/logout", None)).is_ok());
        let anonymous = Identity {
            anonymous: true,
            ..Identity::default()
        };
        assert!(check_csrf(&anonymous, &request("POST", "/auth/logout", None)).is_ok());

        // An empty stored token still fails closed.
        let empty = account(Some(""));
        assert!(check_csrf(&empty, &request("POST", "/auth/logout", Some(""))).is_err());
        // A safe method is still safe, and login is still exempt.
        assert!(check_csrf(&empty, &request("GET", "/domains", None)).is_ok());
        assert!(check_csrf(&empty, &request("POST", LOGIN_PATH, None)).is_ok());

        // Setup joins login's exemption by path, for every identity: it runs
        // before the first account exists, so no token can have been issued.
        // The trusted-header identity that arrives with an account and no token
        // is the case the exemption is spelled out for - it is told nothing
        // about CSRF here, and the handler answers it 410 anyway.
        for identity in [&session, &tokenless_account, &nobody, &anonymous, &empty] {
            assert!(
                check_csrf(identity, &request("POST", SETUP_PATH, None)).is_ok(),
                "setup is pre-session, like login"
            );
        }
        // And nothing else moved: the same identity still owes a token
        // everywhere else.
        assert!(check_csrf(&session, &request("POST", "/users", None)).is_err());
    }

    #[test]
    fn knowledge_none_passes_the_instance_gate_and_writes_nothing() {
        let account = |role| Identity {
            user: Some(User {
                name: "ada".to_string(),
                display: "Ada".to_string(),
                email: None,
                role,
                disabled: false,
                last_seen: None,
                reflection: auth_store::ReflectionLevel::Default,
                sign_in: None,
                github_linked: None,
            }),
            csrf: None,
            anonymous: false,
        };
        assert!(
            account(Role::None).require_viewer().is_ok(),
            "what it reads is decided per domain"
        );
        assert!(
            account(Role::None).require_account().is_ok(),
            "its own tokens and memberships"
        );
        let err = account(Role::None).require_editor().unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        assert!(
            err.detail.contains("knowledge level is none"),
            "{}",
            err.detail
        );
        assert!(account(Role::None).require_admin().is_err());
    }

    #[test]
    fn require_editor_separates_roles_the_same_way() {
        let account = |role| Identity {
            user: Some(User {
                name: "ada".to_string(),
                display: "Ada".to_string(),
                email: None,
                role,
                disabled: false,
                last_seen: None,
                reflection: auth_store::ReflectionLevel::Default,
                sign_in: None,
                github_linked: None,
            }),
            csrf: None,
            anonymous: false,
        };
        assert!(account(Role::Editor).require_editor().is_ok());
        assert!(account(Role::Admin).require_editor().is_ok());
        assert_eq!(
            account(Role::Viewer).require_editor().unwrap_err().status,
            axum::http::StatusCode::FORBIDDEN
        );
        let anonymous = Identity {
            anonymous: true,
            ..Identity::default()
        };
        assert_eq!(
            anonymous.require_editor().unwrap_err().status,
            axum::http::StatusCode::UNAUTHORIZED,
            "the anonymous viewer is told to log in: anonymous identities never write"
        );
    }

    #[test]
    fn auth_oauth_round_trips_and_needs_auth_mcp() {
        let mut config = GlobalConfig::default();
        assert!(!config.auth_oauth_configured());
        apply(&mut config, "auth.oauth", "true").unwrap();
        assert!(config.auth_oauth_configured());
        assert_eq!(oauth_effective(&config), ("true".to_string(), false));

        let no_env = EnvOverlay::default();
        assert!(change_note("auth.oauth", &no_env).is_some());

        let err = AuthCfg::resolve(&config, &config.auth_mcp_configured())
            .expect_err("auth.oauth without auth.mcp must refuse to resolve");
        assert!(err.to_string().contains("auth.mcp"), "{err}");

        unset(&mut config, "auth.oauth").unwrap();
        assert!(!config.auth_oauth_configured());
        assert!(
            config.auth.is_none(),
            "the block this key created goes with it"
        );
    }

    #[test]
    fn auth_oauth_follows_auth_mcp_when_unset() {
        let mut config = GlobalConfig::default();
        assert!(!config.auth_oauth_configured());

        apply(&mut config, "auth.mcp", "true").unwrap();
        assert!(
            config.auth_oauth_configured(),
            "auth.mcp on with the UI served turns OAuth on unasked"
        );
        assert_eq!(oauth_effective(&config), ("true".to_string(), true));

        apply(&mut config, "auth.oauth", "false").unwrap();
        let (value, is_default) = oauth_effective(&config);
        assert_eq!(value, "false");
        assert!(!is_default, "an explicit false is no longer derived");

        unset(&mut config, "auth.oauth").unwrap();
        assert!(
            config.auth_oauth_configured(),
            "unset returns to following auth.mcp, still true"
        );

        apply(&mut config, "service.ui", "false").unwrap();
        assert!(
            !config.auth_oauth_configured(),
            "a derived value never turns on where it cannot be served"
        );
        AuthCfg::resolve(&config, &config.auth_mcp_configured())
            .expect("a derived oauth value must never trip the auth.mcp guard");
        // The daemon guards in `http_base` (`service.api`, `service.ui`) are
        // private to `daemon.rs` and not reachable from here;
        // `a_derived_oauth_value_never_trips_the_daemon_guards` in
        // `crates/service/tests/rest/rest_api.rs` pins the property this config algebra implies -
        // an instance that only ever set `auth.mcp` true keeps starting.
    }
}
