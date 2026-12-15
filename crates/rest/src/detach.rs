//! Writes outlive their request.
//!
//! The HTTP server drops a handler's future when its client goes away (a
//! timeout, a closed connection). A write dropped halfway is cut off between
//! its steps: between the file and its index row, or inside a store
//! transaction. [`detached_writes`] runs every request with a method that
//! writes on a task of its own and waits for it there, so a dropped request
//! drops only the wait and the write finishes. Reads pass through as they are:
//! a dropped read leaves nothing behind, and the co-editing socket's upgrade
//! is a `GET` that has to stay on the connection's own task.

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::Method;

use crate::error::ApiError;

/// Whether `method` is one a write arrives with.
fn writes(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// The middleware: a write runs on a task of its own, anything else in
/// place. Apply it with `axum::middleware::from_fn(detached_writes)`.
///
/// The task carries the request it serves (its span and its request id), so
/// its log lines and a failure it answers name that request. A write that
/// panics is logged with its method, route, domain, account and what the
/// panic said, and answered with the request id to report.
pub async fn detached_writes(request: Request, next: Next) -> Response {
    if !writes(request.method()) {
        return next.run(request).await;
    }
    let facts = crystalline_engine::request_id::current();
    let domain = domain_of(request.uri().path());
    let work = tokio::spawn(tracing::Instrument::instrument(
        crystalline_engine::request_id::within(facts.clone(), next.run(request)),
        tracing::Span::current(),
    ));
    match work.await {
        Ok(response) => response,
        Err(e) => {
            let payload = if e.is_panic() {
                crystalline_engine::request_id::panic_payload(&*e.into_panic())
            } else {
                e.to_string()
            };
            let method = facts.as_ref().map(|f| f.method().to_string());
            let route = facts.as_ref().and_then(|f| f.route());
            let account = facts.as_ref().and_then(|f| f.account());
            tracing::error!(
                method,
                route,
                domain,
                account,
                payload,
                "a write request stopped unexpectedly"
            );
            ApiError::hidden(format!("the write stopped unexpectedly: {payload}")).into_response()
        }
    }
}

/// The domain a path under `/domains/{domain}` names, for the log.
fn domain_of(path: &str) -> Option<String> {
    path.strip_prefix("/domains/")
        .and_then(|rest| rest.split('/').next())
        .filter(|domain| !domain.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::{domain_of, writes};
    use http::Method;

    #[test]
    fn the_domain_is_read_from_a_domain_path_only() {
        assert_eq!(domain_of("/domains/eng/engrams").as_deref(), Some("eng"));
        assert_eq!(domain_of("/domains/eng").as_deref(), Some("eng"));
        assert_eq!(domain_of("/users/ada"), None);
        assert_eq!(domain_of("/domains/"), None);
    }

    #[test]
    fn only_the_writing_methods_are_detached() {
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(writes(&method), "{method}");
        }
        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(!writes(&method), "{method}");
        }
    }
}
