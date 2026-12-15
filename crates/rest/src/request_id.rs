//! A request id on every answer, and every failure logged with it.
//!
//! [`tag`] gives each HTTP request an id (`crystalline_engine::request_id`
//! says which), answers it in the `x-request-id` header and runs the request
//! in a `request` span that carries `request_id`, `method`, `route` (the
//! matched template, recorded by the auth guard once routing is done) and
//! `account`. Every log line inside the request carries them.
//!
//! An answer of 500 or more of the JSON API or the MCP transport logs one
//! ERROR `request failed` with the cause the error had ([`FailureCause`]);
//! a 4xx, and a 5xx of a probe or the app shell, logs at DEBUG. The body of a 5xx
//! problem detail carries the id as `request_id`, so a person can report it.
//!
//! A handler that panics outside a detached write drops its connection:
//! the panic hook's ERROR `panic` line, written inside the request span,
//! carries the id, and no `request failed` line follows.
//!
//! The layer is applied twice: around the whole HTTP surface (the JSON API,
//! the MCP transport and the app shell) and around the JSON API's own router,
//! for a router built without the daemon. The second one finds the request
//! already tagged and does nothing.

use std::sync::Arc;

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use crystalline_engine::request_id::{self, RequestFacts};
use http::HeaderValue;
use tracing::Instrument as _;

/// What a failed answer had as its cause, beyond what the caller is told.
/// Set on the response by [`crate::ApiError`] for a 5xx; logged by [`tag`].
#[derive(Clone, Debug)]
pub struct FailureCause(pub String);

/// The route a request that matched none is logged under.
pub const UNMATCHED: &str = "unmatched";

/// The middleware: see the module docs. Apply it with
/// `axum::middleware::from_fn(tag)`.
pub async fn tag(mut request: Request, next: Next) -> Response {
    if request.extensions().get::<Arc<RequestFacts>>().is_some() {
        return next.run(request).await;
    }
    let id = request
        .headers()
        .get(request_id::HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| request_id::accepted(value))
        .map_or_else(request_id::mint, str::to_string);
    let method = request.method().as_str().to_string();
    // At ERROR, so the span is on whenever an error line is: under
    // `RUST_LOG=warn` an INFO span would be off and the lines inside the
    // request would lose their id.
    let span = tracing::error_span!(
        "request",
        request_id = %id,
        method = %method,
        route = tracing::field::Empty,
        account = tracing::field::Empty,
    );
    let facts = RequestFacts::new(id, &method, span.clone());
    request.extensions_mut().insert(facts.clone());
    let mut response = request_id::within(Some(facts.clone()), next.run(request))
        .instrument(span.clone())
        .await;
    if let Ok(value) = HeaderValue::from_str(facts.id()) {
        response.headers_mut().insert(request_id::HEADER, value);
    }
    let status = response.status();
    let cause = response.extensions().get::<FailureCause>().cloned();
    // A failure of the JSON API or the MCP transport is a routed request or
    // an error with a cause. A 503 of `/ready` while the instance waits, or
    // of the app shell with no bundle, is neither, and a probe that asks
    // every few seconds must not fill the log with ERROR lines.
    let served = cause.is_some() || facts.route().is_some();
    let route = facts.route().unwrap_or_else(|| UNMATCHED.to_string());
    let account = facts.account();
    let _inside = span.enter();
    if status.is_server_error() && served {
        let error = cause.map_or_else(|| format!("answered {status}"), |cause| cause.0);
        tracing::error!(
            request_id = facts.id(),
            method = facts.method(),
            route,
            status = status.as_u16(),
            account,
            error,
            "request failed"
        );
    } else if status.is_client_error() || status.is_server_error() {
        tracing::debug!(
            request_id = facts.id(),
            method = facts.method(),
            route,
            status = status.as_u16(),
            account,
            "request refused"
        );
    }
    response
}

/// Records the matched route and the account on the current request, if it
/// is tagged. Called by the auth guard, which runs once routing is done.
pub(crate) fn note(request: &Request, account: Option<&str>) {
    let Some(facts) = request.extensions().get::<Arc<RequestFacts>>() else {
        return;
    };
    if let Some(route) = request.extensions().get::<axum::extract::MatchedPath>() {
        facts.set_route(route.as_str());
    }
    if let Some(account) = account {
        facts.set_account(account);
    }
}
