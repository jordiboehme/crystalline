//! How a REST request fails, and how a conditional one succeeds without a
//! body: the shared vocabulary of failure and preconditions this surface
//! answers with.
//!
//! The failure half is [`ApiError`], the single error type every handler
//! returns, rendered as an RFC 9457 problem detail so a browser client can
//! branch on `status` alone. axum's own extractors reject in plain text, which
//! would put a second error shape on the wire for exactly the requests a
//! client is most likely to get wrong. [`ApiQuery`], [`ApiPath`] and
//! [`ApiJson`] wrap them so every rejection arrives as a problem detail too;
//! the router pairs them with a method-not-allowed fallback (see
//! [`ApiError::method_not_allowed`]) so the last plain-text answer axum can
//! produce is covered as well.
//!
//! The precondition half is the ETag machinery every conditional single
//! resource read and write shares, here rather than in one of the three route
//! modules that use it so all three agree by construction: [`if_match`] reads
//! the strong validator a write must carry, [`precondition_failed`] renders
//! the 412 it fails with (a [`ConflictDetail`], which carries the current
//! version so a client can merge), [`if_none_match_matches`] decides whether a
//! read may answer 304 and documents the shape of that 304, [`versioned_etag`]
//! builds the tag a manifest or an engram read carries so a cached JSON shape
//! from an older release is never mistaken for the current one, and
//! [`REVALIDATE`] is the `Cache-Control` both the 200 and the 304 carry.

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use crate::auth_store::GITHUB_ID_TAKEN;
use crate::engine::{
    EngineError, FILE_HOSTED_MARK, FILE_NO_HOST_MARK, LinkSetupReason, ONLY_ELSEWHERE,
    TEAM_CHANGED_SINCE,
};

/// An error response in RFC 9457 shape. `title` is a short stable slug a
/// client may match on; `detail` carries the engine's own message verbatim,
/// which is already actionable product copy.
#[derive(Debug)]
pub struct ApiError {
    /// The HTTP status, also mirrored into the body's `status` member.
    pub status: StatusCode,
    /// A short, stable, human-readable summary of the problem type.
    pub title: &'static str,
    /// The specific occurrence, safe to show to the caller.
    pub detail: String,
    /// An RFC 9457 extension member of the setup refusal. See
    /// [`ApiError::token_required`]; `None` on every other failure, and the
    /// member is then absent from the body entirely.
    pub token_required: Option<bool>,
    /// How many seconds until a refused caller may try again, sent as
    /// `Retry-After`. `None` on every refusal that has no answer to that, and
    /// the header is then absent entirely.
    ///
    /// Never zero by construction at the call sites: a `Retry-After: 0`
    /// invites an immediate retry into the same refusal, which is the rule
    /// `super::oauth`'s registration limiter already states for its own 429.
    pub retry_after: Option<u64>,
    /// Where a domain's Reflection lives, on the 409 a non-home instance
    /// answers a reflection route with. `None` on every other failure, and
    /// the member is then absent from the body.
    pub home_url: Option<String>,
    /// Why a GitHub link cannot start because of the App's setup. See
    /// [`ApiError::reason`]; `None` on every other failure, and the member
    /// is then absent from the body.
    pub reason: Option<LinkSetupReason>,
    /// What went wrong on the server, for the log only: the internal text
    /// (a path, SQL, a library's error) with its whole cause chain. Set on a
    /// failure whose `detail` is the fixed sentence of
    /// [`ApiError::hidden`]; the request's failure line logs it.
    pub cause: Option<String>,
}

impl ApiError {
    /// A 404 for a resource that does not exist.
    pub fn not_found(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::NOT_FOUND,
            title: "not found",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 401 for a request that carries no identity the server accepts. The
    /// browser client reads this as "show the login form".
    pub fn unauthorized(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::UNAUTHORIZED,
            title: "unauthorized",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 403 for a caller the server knows and will not serve this to: an
    /// account without the role, a disabled account, or a mutating request
    /// missing its CSRF token. Logging in again cannot help, which is what
    /// separates it from [`ApiError::unauthorized`].
    pub fn forbidden(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::FORBIDDEN,
            title: "forbidden",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 409 for a request the server understood, is allowed to serve, and
    /// refuses because carrying it out would break a rule about the state
    /// rather than about the request: a name already taken, or an edit that
    /// would leave the installation without an admin. Nothing about the request
    /// can be corrected to make it succeed - something else has to change
    /// first, which is what separates it from [`ApiError::unprocessable`].
    pub fn conflict(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::CONFLICT,
            title: "conflict",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 410 for something that existed and is over for good: an invite link
    /// that was used, revoked or ran out. Asking again cannot help.
    pub fn gone(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::GONE,
            title: "gone",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 422 for a request the server understood but cannot act on, matching
    /// the status the engine's own caller errors take.
    pub fn unprocessable(detail: impl Into<String>) -> ApiError {
        unprocessable_error(detail.into())
    }

    /// A 500 for a failure that is not the caller's fault.
    pub fn internal(detail: impl Into<String>) -> ApiError {
        internal_error(detail.into())
    }

    /// A 500 whose cause the caller is not told: `cause` (a path, SQL, a
    /// library's error) goes only to the log, and the caller reads one fixed
    /// sentence with the request id to report
    /// (`crystalline_engine::request_id::sentence`).
    ///
    /// The id is the current request's, the one its response carries in
    /// `x-request-id` and `request_id`; outside a request a new one.
    pub fn hidden(cause: impl Into<String>) -> ApiError {
        let id = crystalline_engine::request_id::current_id()
            .unwrap_or_else(crystalline_engine::request_id::mint);
        let mut error = internal_error(crystalline_engine::request_id::sentence(&id));
        error.cause = Some(cause.into());
        error
    }

    /// A store error as the caller is told it. A refusal the store worded
    /// for a person (a [`crate::auth_store::StoreRefusal`] anywhere in the
    /// chain: a reserved name, an empty membership, a used invite) keeps its
    /// own sentence as a 422; anything else is a failure on the server's
    /// side and is [`ApiError::hidden`].
    ///
    /// The fallback of every store mapping, so a refusal kind no branch
    /// above it names still reaches the person as words they can act on.
    pub fn store_failure(e: anyhow::Error) -> ApiError {
        match e
            .chain()
            .find_map(|cause| cause.downcast_ref::<crate::auth_store::StoreRefusal>())
        {
            Some(refusal) => ApiError::unprocessable(refusal.to_string()),
            None => ApiError::hidden(format!("{e:#}")),
        }
    }

    /// A 428 for a write that arrived without its `If-Match`. The detail names
    /// the header and where its token comes from (the detail read's ETag).
    pub fn precondition_required(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::PRECONDITION_REQUIRED,
            title: "precondition required",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 412 for a write whose precondition does not hold, with a plain
    /// detail and nothing else: an upload's `If-None-Match: *` onto a path
    /// that already holds a file. Not [`precondition_failed`], which carries
    /// the markdown a client merges and has none to carry for bytes.
    pub fn precondition_failed_plain(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::PRECONDITION_FAILED,
            title: "precondition failed",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 400 for a header the server can parse as HTTP but whose shape this
    /// surface refuses to accept - a comma-separated `If-Match` list, for
    /// instance, which RFC 9110 allows but this API's "exactly one strong
    /// checksum" contract does not.
    pub fn bad_request(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::BAD_REQUEST,
            title: "invalid request",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 405 for a path that exists but does not serve this method. Mounted as
    /// the router's `method_not_allowed_fallback`, which is the one answer axum
    /// would otherwise produce with an empty body; the `Allow` header axum adds
    /// on the way out survives, so the response still names what does work.
    pub fn method_not_allowed() -> ApiError {
        ApiError {
            status: StatusCode::METHOD_NOT_ALLOWED,
            title: "method not allowed",
            detail: "this path does not serve that method".to_string(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 429 for a caller the server is deliberately slowing down.
    pub fn too_many_requests(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::TOO_MANY_REQUESTS,
            title: "too many requests",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 408 for a body that did not arrive in time.
    pub fn request_timeout(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::REQUEST_TIMEOUT,
            title: "request timeout",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 413 for a body larger than the route takes.
    pub fn payload_too_large(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            title: "payload too large",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// A 503 for a caller the server cannot serve right now but expects to
    /// serve shortly. Distinct from the 429 above: that one is aimed at this
    /// caller, this one is about the instance.
    pub fn service_unavailable(detail: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            title: "service unavailable",
            detail: detail.into(),
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }

    /// Say when the caller may come back. Seconds, never zero.
    pub fn retry_after(mut self, seconds: u64) -> ApiError {
        self.retry_after = Some(seconds.max(1));
        self
    }

    /// Mark this problem document with the `token_required` extension member,
    /// for the one refusal that has a machine-readable answer to "what would
    /// make this work": `POST /auth/setup` refused for a non-local caller by an
    /// instance that actually holds a setup token.
    ///
    /// RFC 9457 extension members are the standard way to say something a
    /// client can act on without parsing prose, and this one exists because the
    /// first-run wizard must decide whether to render a token field at all. It
    /// is set ONLY when a token exists to be entered: an instance that has none
    /// (the loopback bind, which generates no token) refuses without the
    /// member, so the wizard never draws an input that cannot lead anywhere.
    /// The detail stays display-only copy either way.
    ///
    /// A member on [`ProblemDetail`] rather than a second problem type in
    /// [`ConflictDetail`]'s style: this one adds a flag to an ordinary
    /// refusal rather than a payload the caller has to be handed, and a handler
    /// returning `Result<_, ApiError>` can carry it through `?` without giving
    /// up the shared error type.
    pub fn token_required(mut self) -> ApiError {
        self.token_required = Some(true);
        self
    }

    /// Mark this problem document with the `reason` extension member: why a
    /// GitHub link cannot start because of how the instance's GitHub App is
    /// set up. The detail names the admin's fix, with a command or a setting;
    /// the profile shows that to an admin and turns this member into plain
    /// words for everybody else, so it never has to read the prose.
    pub fn reason(mut self, reason: LinkSetupReason) -> ApiError {
        self.reason = Some(reason);
        self
    }

    /// Mark this problem document with the `home_url` extension member: the
    /// address of the instance that holds this domain's Reflection, so a
    /// client can send the reader there instead of parsing the detail.
    pub fn home_url(mut self, url: String) -> ApiError {
        self.home_url = Some(url);
        self
    }

    /// Re-render an axum extractor rejection as a problem detail.
    ///
    /// The status axum chose is kept rather than folded into one of this
    /// module's own: its rejections already distinguish unparseable from
    /// well-formed-but-wrong (400 against 422) and a missing JSON content type
    /// (415), and that classification is more specific than anything this layer
    /// could recover after the fact. Only the rendering changes. The two
    /// accessors each wrapper reads it with are inherent methods on unrelated
    /// rejection types rather than one shared trait, so the call sites repeat
    /// rather than routing through a seam that would only exist to hide three
    /// identical lines.
    fn from_rejection(status: StatusCode, detail: String) -> ApiError {
        let title = match status {
            StatusCode::METHOD_NOT_ALLOWED => "method not allowed",
            StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported media type",
            StatusCode::PAYLOAD_TOO_LARGE => "payload too large",
            s if s.is_server_error() => "internal error",
            _ => "invalid request",
        };
        ApiError {
            status,
            title,
            detail,
            token_required: None,
            retry_after: None,
            home_url: None,
            reason: None,
            cause: None,
        }
    }
}

/// [`axum::extract::Query`] with this module's rejection contract: a query
/// string that will not deserialize answers in problem+json instead of text.
pub struct ApiQuery<T>(
    /// The deserialized query parameters.
    pub T,
);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<ApiQuery<T>, ApiError> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(ApiQuery(value)),
            Err(rejection) => Err(ApiError::from_rejection(
                rejection.status(),
                rejection.body_text(),
            )),
        }
    }
}

/// [`axum::extract::Path`] with this module's rejection contract.
pub struct ApiPath<T>(
    /// The deserialized path parameters.
    pub T,
);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<ApiPath<T>, ApiError> {
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) => Ok(ApiPath(value)),
            Err(rejection) => Err(ApiError::from_rejection(
                rejection.status(),
                rejection.body_text(),
            )),
        }
    }
}

/// [`axum::Json`] with this module's rejection contract, for request bodies. A
/// response still uses `axum::Json`, which never rejects.
pub struct ApiJson<T>(
    /// The deserialized body.
    pub T,
);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<ApiJson<T>, ApiError> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(ApiJson(value)),
            Err(rejection) => Err(ApiError::from_rejection(
                rejection.status(),
                rejection.body_text(),
            )),
        }
    }
}

/// The wire form of an [`ApiError`]: the RFC 9457 body every failure on this
/// surface carries, and the one schema the OpenAPI document names for every
/// error response.
///
/// Written as a type rather than as an inline `json!` so the document and the
/// response are the same definition: a field renamed here changes both at once,
/// which is the whole reason a generated client can trust the error shape.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[schema(description = "An RFC 9457 problem detail, sent as \
                        `application/problem+json`. Every failure on this \
                        surface has this shape, so a client can branch on \
                        `status` alone.")]
pub struct ProblemDetail {
    /// The problem type URI. Always `about:blank`: `status` and `title` carry
    /// the classification, and this surface publishes no per-problem pages to
    /// point at.
    #[serde(rename = "type")]
    #[schema(example = "about:blank")]
    pub problem_type: &'static str,
    /// The HTTP status, mirrored into the body so a client that only has the
    /// parsed payload can still branch on it.
    #[schema(example = 404)]
    pub status: u16,
    /// A short, stable, human-readable summary of the problem type.
    #[schema(example = "not found")]
    pub title: &'static str,
    /// The specific occurrence, safe to show to the caller.
    #[schema(example = "no engram 'ghost' in domain 'eng'")]
    pub detail: String,
    /// An RFC 9457 extension member, present only on the `403` of
    /// `POST /auth/setup` and only when this instance holds a setup token: the
    /// first-run wizard renders its token field on this member rather than on
    /// the detail prose, so an instance that has no token to enter (the
    /// loopback bind generates none) never causes a dead-end input to be
    /// drawn. Absent from every other problem document on this surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = true)]
    pub token_required: Option<bool>,
    /// An RFC 9457 extension member, present only on the `409` a reflection
    /// route answers when this domain's Reflection lives on another instance:
    /// that instance's address, where the reader is sent. Absent from every
    /// other problem document on this surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "https://team.example.com")]
    pub home_url: Option<String>,
    /// An RFC 9457 extension member, present only on a refusal to start a
    /// GitHub link (`POST /me/github-link/start`) because of how this
    /// instance's GitHub App is set up: `no_app` (none is configured),
    /// `app_unusable` (one is configured and cannot be used), `keychain`
    /// (the keychain that holds it cannot be read), `no_client_secret` or
    /// `no_public_url` (`service.public_url` is not set). The profile says
    /// the cause in plain words to a person who is not an admin and shows an
    /// admin the detail, which names the fix. Absent from every other
    /// problem document on this surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "no_client_secret")]
    pub reason: Option<&'static str>,
    /// An RFC 9457 extension member, present on every failure with a status
    /// of 500 or more: the id of the request, also sent as the
    /// `x-request-id` header. A person reports it, and an operator finds
    /// every log line of the request by it. Absent below 500.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "3f9a1c0b7d2e4a58")]
    pub request_id: Option<String>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // Read before `self.detail` is moved into the body below.
        let retry_after = self.retry_after;
        // A failure on the server's side names the request it failed, so a
        // person can report it. One whose cause is hidden already says the
        // fixed sentence with that id ([`ApiError::hidden`]), and its cause
        // goes to the log through the request's failure line
        // (`crate::request_id::tag`). A detail a handler set after the
        // conversion is its own choice and is kept.
        let server_side = self.status.is_server_error();
        let request_id = server_side.then(|| {
            crystalline_engine::request_id::current_id()
                .unwrap_or_else(crystalline_engine::request_id::mint)
        });
        let cause = server_side.then(|| self.cause.unwrap_or_else(|| self.detail.clone()));
        let body = ProblemDetail {
            problem_type: "about:blank",
            status: self.status.as_u16(),
            title: self.title,
            detail: self.detail,
            token_required: self.token_required,
            home_url: self.home_url,
            reason: self.reason.map(LinkSetupReason::as_str),
            request_id,
        };
        let mut resp = (self.status, axum::Json(body)).into_response();
        if let Some(cause) = cause {
            resp.extensions_mut()
                .insert(crate::request_id::FailureCause(cause));
        }
        // `axum::Json` writes `application/json`; RFC 9457 requires the
        // problem media type, so the header is replaced rather than appended.
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/problem+json"),
        );
        // Only the refusals that know when to come back carry the header; on
        // every other failure it is absent rather than guessed at.
        if let Some(seconds) = retry_after
            && let Ok(value) = axum::http::HeaderValue::from_str(&seconds.to_string())
        {
            resp.headers_mut()
                .insert(axum::http::header::RETRY_AFTER, value);
        }
        resp
    }
}

/// The If-Match token: the unquoted strong checksum a write compares against.
///
/// 428 when the header is absent - the client forgot the contract, and the
/// answer says where the token comes from. `*`, a weak `W/` validator and an
/// empty token are 422: this surface versions by strong content checksum only,
/// and matching "any version" would make If-Match decorative. A
/// comma-separated list (`"a", "b"`) is RFC 9110-legal but 400: naively
/// trimming quotes off it would silently mangle it into a malformed token
/// instead of refusing it, and this surface's tokens are hex, so a comma can
/// never appear in a legitimate one.
///
/// A manifest or an engram's `ETag` is versioned (see [`versioned_etag`]), so
/// the token here may carry a trailing `-{version}` too. It is stripped
/// before the checksum is returned: the content is what this guard protects,
/// and a tag copied from a response written by another version of this binary
/// is still a valid precondition when its checksum matches, whatever version
/// wrote it. The `-ro` an engram read adds for a reader who may not write is
/// stripped the same way. An attachment's `If-Match` (were one ever added)
/// would carry no such suffix, since the plain content hash has no shape to
/// version.
pub fn if_match(headers: &axum::http::HeaderMap) -> Result<String, ApiError> {
    let raw = headers
        .get(axum::http::header::IF_MATCH)
        .ok_or_else(|| {
            ApiError::precondition_required(
                "this write requires an If-Match header carrying the ETag \
                 from the detail read, so a stale save is refused instead of \
                 clobbering someone else's change",
            )
        })?
        .to_str()
        .map_err(|_| ApiError::unprocessable("the If-Match header is not readable text"))?
        .trim();
    if raw.contains(',') {
        return Err(ApiError::bad_request(
            "the If-Match header carries more than one entity tag; this \
             surface expects exactly one strong checksum from the detail \
             read, not a comma-separated list",
        ));
    }
    if raw == "*" || raw.starts_with("W/") {
        return Err(ApiError::unprocessable(
            "If-Match must carry the strong content checksum from the detail \
             read, not a wildcard or a weak validator",
        ));
    }
    let token = raw.trim_matches('"');
    // The checksum is hex and a version never contains one, so the first `-`
    // is always the boundary between them, whichever form arrived: the bare
    // checksum Fluid sends from the body, or the versioned tag a client that
    // copied the header sends back.
    let checksum = token
        .split_once('-')
        .map_or(token, |(checksum, _)| checksum);
    if checksum.is_empty() {
        return Err(ApiError::unprocessable("the If-Match token is empty"));
    }
    Ok(checksum.to_string())
}

/// Whether an upload asks to only create: `If-None-Match: *` (RFC 9110:
/// "only if nothing is there"). Absent is `false`, `*` (whitespace around it
/// aside) is `true`, and anything else is 422: an upload has no entity tag
/// to compare, so a list, a quoted tag or a weak `W/*` would read as a
/// precondition the server never checks. Not [`if_none_match_matches`],
/// which is permissive on purpose because it only guards a read.
pub fn create_only(headers: &axum::http::HeaderMap) -> Result<bool, ApiError> {
    let Some(value) = headers.get(axum::http::header::IF_NONE_MATCH) else {
        return Ok(false);
    };
    match value.to_str().map(str::trim) {
        Ok("*") => Ok(true),
        _ => Err(ApiError::unprocessable(
            "If-None-Match on an upload takes only *",
        )),
    }
}

/// `Cache-Control` for every conditional single-resource read, sent on both
/// the 200 and the 304: store it, but revalidate before every use.
///
/// With no `Cache-Control`, no `Expires` and no `Last-Modified`, RFC 9111
/// section 4.2.2 lets a cache invent a heuristic freshness lifetime and reuse a
/// stored response with no request to this server at all - which skips
/// `If-None-Match` entirely rather than skipping only the body, so a save
/// elsewhere would go unnoticed by an already-cached reader. `no-cache`
/// despite its name means "store it, revalidate it every time", not "do not
/// store it": with the strong `ETag` these reads already carry, the
/// revalidation costs one cheap 304 and no body. The 304 repeats the header
/// too, since a 304 updates the stored response's own headers and dropping it
/// there would let the very response it refreshes go heuristically fresh.
pub const REVALIDATE: &str = "no-cache";

/// Whether the request's `If-None-Match` covers the given strong validator.
///
/// Deliberately more forgiving than [`if_match`], which guards a write: this
/// one only decides whether to resend bytes the client may already have, so a
/// list of candidates, a `*` wildcard and a weak validator are all honoured
/// rather than refused. Nothing is lost by being wrong in the permissive
/// direction either, since the worst outcome is a full response the client
/// discards.
///
/// `tag` is whatever the caller's own `ETag` carries, not necessarily a bare
/// checksum: the manifest and engram routes pass a [`versioned_etag`] and the
/// attachment route passes the plain content hash, and this function is
/// indifferent to which - it only ever does an exact comparison against
/// whatever it is handed.
///
/// # The 304 this gates
///
/// The canonical statement of that response's shape, kept here because three
/// routes build the same one (the manifest, an engram and an attachment) and
/// each of them points at this paragraph rather than repeating it. RFC 9110: a
/// 304 carries the validator it matched and no body, so the client goes on
/// caching under the same token; and it repeats [`REVALIDATE`] as well, since
/// a 304 updates the stored response's own headers and dropping the directive
/// there would let the very response it refreshes turn heuristically fresh.
pub fn if_none_match_matches(headers: &axum::http::HeaderMap, tag: &str) -> bool {
    let Some(raw) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    raw.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*"
            || candidate
                .strip_prefix("W/")
                .unwrap_or(candidate)
                .trim_matches('"')
                == tag
    })
}

/// The versioned strong validator a manifest or an engram read carries.
///
/// Both answer with JSON whose shape the core crate has changed between
/// releases - `sections` on the manifest arrived in 0.18.3, for instance -
/// while their `ETag` was only ever the plain content checksum. A daemon
/// upgraded in place kept answering `If-None-Match` with 304 for a shape a
/// browser had cached from the OLD daemon, so the new field never appeared
/// until the cache was emptied by hand: the bytes had not changed, but what
/// they mean to this binary had. Folding [`crystalline_core::VERSION`] into
/// the tag makes a shape change a validator change too, so an upgrade is
/// answered fresh exactly once. An attachment's `ETag` stays the plain
/// content hash instead: it serves raw bytes with no shape to version.
pub fn versioned_etag(checksum: &str) -> String {
    format!("{checksum}-{}", crystalline_core::VERSION)
}

/// The wire form of a 412: a problem detail carrying the version the server
/// holds now, so a client can show a merge view instead of just failing.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ConflictDetail {
    #[serde(rename = "type")]
    pub problem_type: &'static str, // "about:blank"
    pub status: u16,         // 412
    pub title: &'static str, // "precondition failed"
    pub detail: String,
    /// The ETag of the version the server holds now, quoted.
    pub current_etag: String,
    /// The full markdown the server holds now, so a client can merge.
    pub current_content: String,
}

/// A 412 for a write whose `If-Match` no longer matches the server's copy,
/// carrying that copy so the caller can merge instead of retrying blind.
///
/// `tag` becomes `current_etag` quoted, verbatim: the manifest and engram
/// routes pass a [`versioned_etag`] here, the same one their next detail read
/// would answer with, so a client that turns around and sends this value back
/// as `If-Match` is sending exactly what [`if_match`] already knows how to
/// read.
pub fn precondition_failed(detail: String, tag: &str, content: String) -> Response {
    let body = ConflictDetail {
        problem_type: "about:blank",
        status: StatusCode::PRECONDITION_FAILED.as_u16(),
        title: "precondition failed",
        detail,
        current_etag: format!("\"{tag}\""),
        current_content: content,
    };
    let mut resp = (StatusCode::PRECONDITION_FAILED, axum::Json(body)).into_response();
    // `axum::Json` writes `application/json`; RFC 9457 requires the problem
    // media type, so the header is replaced rather than appended.
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/problem+json"),
    );
    resp
}

impl From<EngineError> for ApiError {
    /// Mirror `mcp::to_error`'s classification, projected onto HTTP: the
    /// variants it calls caller errors split into "the thing is not there"
    /// (404) and "the request was wrong" (422), and the variants it calls
    /// internal errors become 500. `ReadOnly` is the one divergence from
    /// `mcp::to_error`: HTTP has a status for "the server knows you and
    /// refuses" that MCP does not reach for, and a browser client already
    /// learns `read_only` from `/auth/me`, so this surface answers 403
    /// instead of folding it into the generic 422 caller-error class. The
    /// match is exhaustive so a new variant must be classified here instead
    /// of silently defaulting.
    fn from(e: EngineError) -> ApiError {
        // This answer is worded before anybody knows who asked, so a sentence with
        // a command line, a setting or a host goes to the log. An admin reads it on
        // the GitHub settings screen too.
        // A read-only instance answers the one sentence every REST route
        // refuses a write with there (`crate::READ_ONLY_INSTANCE`), not the
        // engine's own spelling.
        let full = match e {
            EngineError::ReadOnly => crate::READ_ONLY_INSTANCE.to_string(),
            _ => e.to_string(),
        };
        let detail = match crate::engine::neutral_refusal_text(&full) {
            Some(plain) => {
                tracing::warn!("a request was refused: {full}");
                plain
            }
            None => full,
        };
        match e {
            EngineError::UnknownDomain { .. } | EngineError::NotFound(_) => {
                ApiError::not_found(detail)
            }
            // Three variants share the 403: the server knows who is asking and
            // refuses. `ReadOnly` refuses everybody on the instance,
            // `DomainReadOnly` everybody on one domain, `Forbidden` refuses
            // this caller and its message names who would be allowed.
            EngineError::ReadOnly | EngineError::DomainReadOnly(_) | EngineError::Forbidden(_) => {
                ApiError::forbidden(detail)
            }
            // A second divergence for the same reason: HTTP has a status for
            // "the request is fine, the resource is busy", and a client that
            // reads 409 knows to retry once the sign-in in flight is done,
            // where a 422 would read as "your request was wrong".
            // And a third: the request is well formed and the caller is
            // allowed to make it, but the resource is in a state - a virtual
            // domain holding engrams - that this request would destroy without
            // saying so. 409 is what a client re-sends with the flag; 403 would
            // read as an authorization problem and 422 as a malformed request,
            // and it is neither.
            EngineError::ConnectInProgress | EngineError::ConfirmationRequired(_) => {
                ApiError::conflict(detail)
            }
            // And a fifth: a write onto a path only the previous host of a
            // host move has. The request is fine and this instance's disk is
            // not, on every route that writes engrams, pages or files.
            EngineError::Conflict(ref text) if text.contains(ONLY_ELSEWHERE) => {
                ApiError::conflict(detail)
            }
            // And a seventh: a GitHub account that is already linked to
            // another Crystalline account. The request is fine; the GitHub
            // account is taken until an admin unlinks it there, and the
            // store's sentence says so.
            EngineError::Conflict(ref text) if text.contains(GITHUB_ID_TAKEN) => {
                ApiError::conflict(detail)
            }
            // And an eighth: a resolve made against a team side the person
            // was not shown. The request is fine; the team's text moved
            // since it was read, so the client reads the sides again.
            EngineError::Conflict(ref text) if text.contains(TEAM_CHANGED_SINCE) => {
                ApiError::conflict(detail)
            }
            // And a sixth: a write into a file domain another instance on
            // this shared database hosts. The request is fine; this instance
            // is not the one that writes the domain.
            EngineError::Conflict(ref text)
                if text.contains(FILE_HOSTED_MARK) || text.contains(FILE_NO_HOST_MARK) =>
            {
                ApiError::conflict(detail)
            }
            // And a fourth shares the 422 with the malformed requests: the
            // request is well formed and the caller may make it, but the
            // domain it names takes changes in a shape this call did not
            // satisfy. The message is the way in, so it travels whole.
            EngineError::Ambiguous(_)
            | EngineError::Conflict(_)
            | EngineError::Invalid(_)
            | EngineError::ConfigUnreadable(_)
            | EngineError::Refused(_)
            | EngineError::EnvTokenConnect => unprocessable_error(detail),
            EngineError::Remote(remote) => remote_to_api_error(remote, detail),
            // The internal text (a path, SQL, a library's error) goes to the
            // log only; the caller reads the sentence with the request id.
            EngineError::Io { .. } | EngineError::Internal(_) => {
                ApiError::hidden(crystalline_engine::request_id::error_chain(&e))
            }
            // The database had no free connection in time: nothing was done,
            // and the sentence says to try again.
            EngineError::Busy(_) => ApiError::service_unavailable(detail),
            // A change that may not be stored keeps its own sentence: the
            // person must know whether it was stored and whether to try
            // again. It still names the request, and its cause goes to the
            // log like any failure on the server's side.
            EngineError::ConfigMaybeStored(ref text) => {
                let id = crystalline_engine::request_id::current_id()
                    .unwrap_or_else(crystalline_engine::request_id::mint);
                let mut error = internal_error(maybe_stored_detail(text, &id));
                error.cause = Some(crystalline_engine::request_id::error_chain(&e));
                error
            }
        }
    }
}

impl From<anyhow::Error> for ApiError {
    /// Classify an engine error that has already been erased into `anyhow`,
    /// so a handler can use `?` on either error type. Any other error is a
    /// store refusal with its own sentence or a hidden 500
    /// ([`ApiError::store_failure`]).
    fn from(e: anyhow::Error) -> ApiError {
        match e.downcast::<EngineError>() {
            Ok(engine) => engine.into(),
            Err(other) => ApiError::store_failure(other),
        }
    }
}

/// Split a collaboration error the way `mcp::remote_to_error` does: transient
/// or environmental variants are never the caller's mistake and stay 500,
/// GitHub's rate limit is a 503 with the wait when GitHub named its end,
/// genuine input problems become 422 - a teaching refusal (`Refused`) among
/// them, since its message is the way out of a situation the request itself
/// created and a 500 would file it as a server fault, and an organization
/// policy refusal (single sign-on, OAuth app restrictions) beside it, which
/// names the page that clears it, and a GitHub App not installed on the
/// repository, whose message is the install url - and a repository or
/// proposal that does not exist becomes a 404. An endpoint the GitHub server
/// does not offer stays a 500.
fn remote_to_api_error(e: crystalline_remote::RemoteError, detail: String) -> ApiError {
    use crystalline_remote::RemoteError;
    match e {
        RemoteError::Offline { .. }
        | RemoteError::AuthExpired { .. }
        | RemoteError::AuthPending
        | RemoteError::Api { .. }
        | RemoteError::WorkingTree { .. }
        | RemoteError::Credential { .. }
        | RemoteError::ServerCredential { .. }
        | RemoteError::AppCredential(_)
        | RemoteError::EndpointMissing { .. }
        | RemoteError::VaultUnavailable
        | RemoteError::VaultKeyMismatch { .. }
        | RemoteError::BaseUnavailable => internal_error(detail),
        // Not a fault here, and it ends on its own.
        RemoteError::RateLimited { reset, .. } => {
            let limited = ApiError::service_unavailable(detail);
            match reset {
                Some(reset) => {
                    let wait = reset.unix_seconds() - crystalline_core::time::now().unix_seconds();
                    limited.retry_after(wait.max(0).unsigned_abs())
                }
                None => limited,
            }
        }
        // This server's own files (a state file, a disk error): the text
        // names a server path, so it goes to the log only.
        RemoteError::Io(_) | RemoteError::State(_) => ApiError::hidden(detail),
        RemoteError::RepoNotFound { .. }
        | RemoteError::NotADomain { .. }
        | RemoteError::ProposalNotFound { .. }
        | RemoteError::ConflictNotFound { .. } => ApiError::not_found(detail),
        RemoteError::NotEnabled
        | RemoteError::NotConnected
        | RemoteError::NoWithdrawTarget { .. }
        | RemoteError::StacksUnsupported
        | RemoteError::NotFastForward { .. }
        | RemoteError::BranchProtected { .. }
        | RemoteError::Refused(_)
        | RemoteError::SsoAuthorizationRequired { .. }
        | RemoteError::OauthAppRestricted { .. }
        | RemoteError::AppNotInstalled { .. }
        | RemoteError::UserNotFound { .. }
        | RemoteError::ConflictsPending { .. } => unprocessable_error(detail),
    }
}

/// What a change that may not be stored tells the caller: its own sentence
/// and the request id to report. Shared with the MCP surface.
pub fn maybe_stored_detail(text: &str, id: &str) -> String {
    format!("{} Request id: {id}.", text.trim_end())
}

/// A 422 for a request the server understood but cannot act on.
fn unprocessable_error(detail: String) -> ApiError {
    ApiError {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        title: "invalid request",
        detail,
        token_required: None,
        retry_after: None,
        home_url: None,
        reason: None,
        cause: None,
    }
}

/// A 500 for a failure that is not the caller's fault.
fn internal_error(detail: String) -> ApiError {
    ApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        title: "internal error",
        detail,
        token_required: None,
        retry_after: None,
        home_url: None,
        reason: None,
        cause: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refusal that knows when the caller may come back says so in the
    /// header, not only in the prose a person reads.
    #[test]
    fn a_refusal_that_says_when_to_come_back_sends_retry_after() {
        let response = ApiError::too_many_requests("slow down")
            .retry_after(7)
            .into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .unwrap(),
            "7"
        );
    }

    /// And a refusal that does not know sends no header at all, rather than a
    /// zero that invites an immediate retry into the same refusal.
    #[test]
    fn a_refusal_without_one_sends_no_retry_after() {
        let response = ApiError::unauthorized("nope").into_response();
        assert!(
            response
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .is_none()
        );
        let floored = ApiError::service_unavailable("busy").retry_after(0);
        assert_eq!(floored.retry_after, Some(1), "a wait is never zero seconds");
    }

    /// A GitHub account linked to another Crystalline account is a 409 that
    /// carries the store's sentence, not the 422 a plain conflict gets.
    #[test]
    fn a_github_account_linked_elsewhere_is_409_with_the_sentence() {
        let err: ApiError = EngineError::Conflict(GITHUB_ID_TAKEN.to_string()).into();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(err.detail, GITHUB_ID_TAKEN);
        let plain: ApiError = EngineError::Conflict("something else".to_string()).into();
        assert_eq!(plain.status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    /// A busy database is a 503 whose sentence reaches the person: nothing
    /// was done, and trying again is safe.
    #[test]
    fn a_busy_database_is_a_503_with_its_sentence() {
        let error = ApiError::from(EngineError::Busy(
            "The database is busy: no connection was free within 5 s (pool size 4). \
             Try again; if it repeats, report it."
                .into(),
        ));
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            error.detail.contains("The database is busy"),
            "{}",
            error.detail
        );
    }

    #[test]
    fn missing_things_are_404_and_bad_requests_are_422() {
        let unknown_domain = EngineError::UnknownDomain {
            domain: "nope".into(),
            registered: vec!["eng".into()],
            config: None,
        };
        assert_eq!(ApiError::from(unknown_domain).status, StatusCode::NOT_FOUND);
        assert_eq!(
            ApiError::from(EngineError::NotFound("no engram".into())).status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            ApiError::from(EngineError::Invalid("bad depth".into())).status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            ApiError::from(EngineError::Internal("store blew up".into())).status,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    /// A `NotADomain` refusal that names a candidate MANIFEST.md reaches this
    /// surface's `detail` whole: `detail` is computed once, from the same
    /// `to_string()` the caller would print, before the status match ever
    /// runs, so the suggestion clause cannot be trimmed to the refusal's
    /// first line by the 404 mapping below it.
    #[test]
    fn not_a_domain_is_not_found_and_the_candidate_reaches_the_client_whole() {
        let e = crystalline_remote::RemoteError::NotADomain {
            repo: "acme/brand-knowledge".to_string(),
            path: None,
            candidates: vec!["memory".to_string()],
            more_candidates: 0,
        };
        let detail = e.to_string();
        let api = remote_to_api_error(e, detail.clone());
        assert_eq!(api.status, StatusCode::NOT_FOUND);
        assert_eq!(api.detail, detail);
        assert!(api.detail.contains("pass memory"), "{}", api.detail);
    }

    /// A failure of this server's own files (a state file, a disk error)
    /// names a server path: it is a hidden 500, the text goes to the log.
    #[test]
    fn a_remote_state_or_io_failure_is_a_hidden_500() {
        for e in [
            crystalline_remote::RemoteError::State(
                "/var/lib/crystalline/origins/kb.json: corrupt".to_string(),
            ),
            crystalline_remote::RemoteError::Io(std::io::Error::other(
                "/var/lib/crystalline/x: denied",
            )),
        ] {
            let api = ApiError::from(EngineError::Remote(e));
            assert_eq!(api.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert!(!api.detail.contains("/var/lib"), "{}", api.detail);
            assert!(
                api.detail.contains("Report this request id"),
                "{}",
                api.detail
            );
            assert!(
                api.cause.as_deref().is_some_and(|c| c.contains("/var/lib")),
                "{:?}",
                api.cause
            );
        }
    }

    /// GitHub's rate limit is no fault of this server and ends on its own: a
    /// 503 with the sentence, and the wait when GitHub named the time.
    #[test]
    fn a_rate_limit_is_a_503_that_says_when_to_come_back() {
        use crystalline_core::time;
        let limited = |reset| {
            let e = crystalline_remote::RemoteError::RateLimited {
                reset,
                answer: None,
            };
            let sentence = e.to_string();
            let api = ApiError::from(EngineError::Remote(e));
            assert_eq!(api.status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(api.detail, sentence);
            api.retry_after
        };
        let wait = limited(Some(time::now() + time::hours(1))).unwrap();
        assert!((3598..=3600).contains(&wait), "{wait}");
        assert_eq!(limited(Some(time::now() - time::hours(1))), Some(1));
        assert_eq!(limited(None), None);
    }

    /// An organization policy refusal is 422 on this surface, beside a
    /// teaching refusal and for the same reason: the token works, nothing on
    /// this instance is broken, and the message names the GitHub page that
    /// clears it. A 500 would file it as a server fault and tell the caller
    /// to wait out a failure they are meant to go and fix.
    #[test]
    fn organization_policy_refusals_are_unprocessable_not_server_faults() {
        for e in [
            crystalline_remote::RemoteError::SsoAuthorizationRequired {
                org: "acme".to_string(),
                url: "https://github.com/orgs/acme/sso?authorization_request=abc".to_string(),
            },
            crystalline_remote::RemoteError::OauthAppRestricted {
                org: "acme".to_string(),
            },
        ] {
            let detail = e.to_string();
            let api = remote_to_api_error(e, detail.clone());
            assert_eq!(api.status, StatusCode::UNPROCESSABLE_ENTITY, "{detail}");
            assert_eq!(api.detail, detail);
        }
    }

    /// The write-endpoint refinement: a read-only instance answers 403, matching
    /// the /auth/me read_only flag a client already branches on. MCP keeps its own
    /// classification; this is the HTTP projection only.
    #[test]
    fn read_only_is_forbidden_on_this_surface() {
        let api = ApiError::from(EngineError::ReadOnly);
        assert_eq!(api.status, StatusCode::FORBIDDEN);
        assert_eq!(api.detail, crate::READ_ONLY_INSTANCE);
    }

    /// If-Match parsing: 428 without the header, the unquoted checksum with it,
    /// and the shapes RFC 9110 allows but a strong-checksum contract refuses.
    #[test]
    fn if_match_demands_one_quoted_strong_validator() {
        use axum::http::{HeaderMap, HeaderValue, header};
        let with = |raw: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::IF_MATCH, HeaderValue::from_str(raw).unwrap());
            h
        };

        assert_eq!(
            if_match(&HeaderMap::new()).unwrap_err().status,
            StatusCode::PRECONDITION_REQUIRED
        );
        assert_eq!(if_match(&with("\"abc123\"")).unwrap(), "abc123");
        assert_eq!(
            if_match(&with("abc123")).unwrap(),
            "abc123",
            "quotes optional on the way in"
        );
        for bad in ["*", "W/\"abc\"", "\"\"", ""] {
            assert_eq!(
                if_match(&with(bad)).unwrap_err().status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{bad:?} is not a strong checksum"
            );
        }
    }

    /// A manifest or an engram's `ETag` carries `{checksum}-{version}`; this
    /// guard accepts that form back, and the bare checksum Fluid sends from
    /// the body's own `checksum` field, whatever version wrote the tag.
    #[test]
    fn if_match_accepts_a_bare_or_a_versioned_checksum() {
        use axum::http::{HeaderMap, HeaderValue, header};
        let with = |raw: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::IF_MATCH, HeaderValue::from_str(raw).unwrap());
            h
        };

        assert_eq!(
            if_match(&with("\"abc123\"")).unwrap(),
            "abc123",
            "the bare form still works"
        );
        assert_eq!(
            if_match(&with(&format!("\"abc123-{}\"", crystalline_core::VERSION))).unwrap(),
            "abc123",
            "today's version"
        );
        assert_eq!(
            if_match(&with("\"abc123-0.18.1\"")).unwrap(),
            "abc123",
            "an older version's tag is still a valid precondition when the \
             checksum matches"
        );
        // A tag that is nothing but the version suffix has no checksum at
        // all, which this surface refuses the same way it refuses any other
        // empty token.
        assert_eq!(
            if_match(&with("\"-0.19.1\"")).unwrap_err().status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    /// RFC 9110 allows a comma-separated `If-Match` list; this surface refuses
    /// it outright (400) rather than mangling it into a bogus single token by
    /// trimming quotes off the whole thing.
    #[test]
    fn if_match_rejects_a_comma_separated_list() {
        use axum::http::{HeaderMap, HeaderValue, header};
        let mut h = HeaderMap::new();
        h.insert(
            header::IF_MATCH,
            HeaderValue::from_str("\"abc123\", \"def456\"").unwrap(),
        );
        let err = if_match(&h).unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(
            err.detail.contains("one") && err.detail.to_lowercase().contains("if-match"),
            "the detail says one ETag is expected: {}",
            err.detail
        );
    }

    /// `if_none_match_matches` honours every form a real cache sends, unlike
    /// `if_match`'s strict contract - a list, a wildcard and a weak validator
    /// all count, since the worst outcome of being wrong here is a full
    /// response the client discards rather than a clobbered write.
    #[test]
    fn if_none_match_honours_the_forms_a_cache_sends() {
        use axum::http::{HeaderMap, header};
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_NONE_MATCH, value.parse().unwrap());
            if_none_match_matches(&headers, "abc123")
        };
        assert!(with("\"abc123\""));
        assert!(with("*"), "a wildcard asks about any version at all");
        assert!(with("W/\"abc123\""), "a weak validator still identifies it");
        assert!(with("\"other\", \"abc123\""), "one of a list is enough");
        assert!(!with("\"other\""));
        assert!(!with(""));
        assert!(
            !if_none_match_matches(&HeaderMap::new(), "abc123"),
            "no header asks for the bytes"
        );
    }

    /// The versioned tag is the checksum, a dash, and this binary's own
    /// version - not the manifest's or the engram's own version of anything.
    #[test]
    fn versioned_etag_appends_this_binarys_version() {
        assert_eq!(
            versioned_etag("abc123"),
            format!("abc123-{}", crystalline_core::VERSION)
        );
    }

    /// The 412 payload is a problem detail with extension members, sent as
    /// application/problem+json like every other failure here.
    #[tokio::test]
    async fn a_precondition_failure_carries_the_current_version() {
        let resp = precondition_failed(
            "the engram changed since it was read".to_string(),
            "abc123",
            "---\ntitle: Now\n---\n".to_string(),
        );
        assert_eq!(resp.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(
            resp.headers()[axum::http::header::CONTENT_TYPE],
            "application/problem+json"
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], 412);
        assert_eq!(body["title"], "precondition failed");
        assert_eq!(body["current_etag"], "\"abc123\"");
        assert!(
            body["current_content"]
                .as_str()
                .unwrap()
                .contains("title: Now")
        );
    }

    /// The setup extension member: present when a refusal was asked to carry it,
    /// and absent from the body entirely otherwise - not `null`, which a client
    /// checking for the key would have to special-case.
    #[tokio::test]
    async fn the_token_required_member_appears_only_when_it_is_set() {
        let body = |error: ApiError| async {
            let resp = error.into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };

        let plain = body(ApiError::forbidden("no")).await;
        assert!(
            plain.get("token_required").is_none(),
            "an ordinary refusal carries no extension member: {plain}"
        );
        let marked = body(ApiError::forbidden("no").token_required()).await;
        assert_eq!(marked["token_required"], true);
        assert_eq!(marked["status"], 403, "and the rest of the shape is intact");
        assert_eq!(marked["title"], "forbidden");
    }

    /// The link setup's extension member: present on the refusal that was
    /// asked to carry it, as its wire string, and absent from the body
    /// entirely otherwise.
    #[tokio::test]
    async fn the_reason_member_appears_only_when_it_is_set() {
        let body = |error: ApiError| async {
            let resp = error.into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };

        let plain = body(ApiError::conflict("no")).await;
        assert!(
            plain.get("reason").is_none(),
            "an ordinary refusal carries no reason: {plain}"
        );
        for (reason, wire) in [
            (LinkSetupReason::NoApp, "no_app"),
            (LinkSetupReason::AppUnusable, "app_unusable"),
            (LinkSetupReason::Keychain, "keychain"),
            (LinkSetupReason::NoClientSecret, "no_client_secret"),
            (LinkSetupReason::NoPublicUrl, "no_public_url"),
        ] {
            let marked = body(ApiError::conflict("no").reason(reason)).await;
            assert_eq!(marked["reason"], wire);
            assert_eq!(marked["status"], 409, "and the rest of the shape is intact");
            assert_eq!(marked["detail"], "no");
        }
    }

    /// The Reflection's extension member: present on the refusal that was
    /// asked to carry it, and absent from the body entirely otherwise.
    #[tokio::test]
    async fn the_home_url_member_appears_only_when_it_is_set() {
        let body = |error: ApiError| async {
            let resp = error.into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };

        let plain = body(ApiError::conflict("no")).await;
        assert!(
            plain.get("home_url").is_none(),
            "an ordinary refusal carries no extension member: {plain}"
        );
        let marked =
            body(ApiError::conflict("elsewhere").home_url("https://team.example.com".into())).await;
        assert_eq!(marked["home_url"], "https://team.example.com");
        assert_eq!(marked["status"], 409, "and the rest of the shape is intact");
        assert_eq!(marked["detail"], "elsewhere");
    }

    /// An axum rejection keeps the status axum chose and gains a title from
    /// this module's stable set, so a client can branch on either.
    #[test]
    fn a_rejection_keeps_its_status_and_gains_a_title() {
        let title = |status| ApiError::from_rejection(status, "why".to_string()).title;
        assert_eq!(title(StatusCode::BAD_REQUEST), "invalid request");
        assert_eq!(title(StatusCode::UNPROCESSABLE_ENTITY), "invalid request");
        assert_eq!(
            title(StatusCode::UNSUPPORTED_MEDIA_TYPE),
            "unsupported media type"
        );
        assert_eq!(title(StatusCode::PAYLOAD_TOO_LARGE), "payload too large");
        assert_eq!(
            title(StatusCode::METHOD_NOT_ALLOWED),
            "method not allowed",
            "the same title the router's own 405 carries"
        );
        assert_eq!(title(StatusCode::INTERNAL_SERVER_ERROR), "internal error");

        let rendered = ApiError::from_rejection(StatusCode::BAD_REQUEST, "why".to_string());
        assert_eq!(rendered.status, StatusCode::BAD_REQUEST);
        assert_eq!(rendered.detail, "why", "axum's own message is kept");
        assert_eq!(ApiError::method_not_allowed().title, "method not allowed");
    }

    /// A change that may not be stored keeps its sentence, so the person
    /// knows whether to try again, and names the request to report.
    #[tokio::test]
    async fn a_change_that_may_not_be_stored_keeps_its_sentence() {
        let facts = crystalline_engine::request_id::RequestFacts::new(
            "ingress-42".into(),
            "PATCH",
            tracing::Span::none(),
        );
        let text = "The change was not stored. Try again.";
        let response = crystalline_engine::request_id::within(Some(facts), async {
            ApiError::from(EngineError::ConfigMaybeStored(text.to_string())).into_response()
        })
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let cause = response
            .extensions()
            .get::<crate::request_id::FailureCause>()
            .cloned()
            .expect("the cause goes to the failure line");
        assert!(cause.0.contains(text), "{}", cause.0);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["detail"],
            "The change was not stored. Try again. Request id: ingress-42."
        );
        assert_eq!(body["request_id"], "ingress-42");
    }

    #[test]
    fn an_anyhow_error_keeps_its_engine_classification() {
        let erased: anyhow::Error = EngineError::NotFound("no engram".into()).into();
        let api = ApiError::from(erased);
        assert_eq!(api.status, StatusCode::NOT_FOUND);
        assert_eq!(api.detail, "no engram");

        let plain = ApiError::from(anyhow::anyhow!("something else"));
        assert_eq!(plain.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
