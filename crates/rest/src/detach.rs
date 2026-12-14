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
pub async fn detached_writes(request: Request, next: Next) -> Response {
    if !writes(request.method()) {
        return next.run(request).await;
    }
    let work = tokio::spawn(tracing::Instrument::instrument(
        next.run(request),
        tracing::Span::current(),
    ));
    match work.await {
        Ok(response) => response,
        Err(e) => {
            tracing::error!("a write request stopped unexpectedly: {e}");
            ApiError::internal("the request stopped unexpectedly").into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::writes;
    use http::Method;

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
