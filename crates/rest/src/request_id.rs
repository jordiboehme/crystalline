//! A request id on every answer, and every failure logged with it.
//!
//! [`tag`] gives each HTTP request an id (`crystalline_engine::request_id`
//! says which), answers it in the `x-request-id` header and runs the request
//! in a `request` span that carries `request_id`, `method`, `route` (the
//! matched template, recorded by the auth guard once routing is done) and
//! `account`. Every log line inside the request carries them.
//!
//! An answer of 500 or more of the JSON API, the MCP transport or the control
//! route logs one ERROR `request failed` with the cause the error had
//! ([`FailureCause`]). A 503 is a refusal the server chose (a stream cap, the
//! sign-in limiter, a busy co-editing session, a busy or unreachable
//! database): it logs a WARN `request refused` once per route every ten
//! minutes, with the count left out since, and DEBUG in between. A 4xx, and a
//! 5xx of a probe or the app shell, logs at DEBUG. The body of a 5xx problem
//! detail carries the id as `request_id`, so a person can report it.
//!
//! A handler that panics answers a hidden 500 with the request's own id,
//! like any failure on the server's side: the panic hook's ERROR `panic`
//! line carries the place, and `request failed` carries the payload.
//!
//! The same requests, those with a route, are measured once the answer's head
//! is there (`crystalline_core::metrics::http_request`): the JSON API, the MCP
//! transport and the control route, and not a probe or a file of the app.
//! A request whose client left before the answer is not measured.
//!
//! The layer is applied twice: around the whole HTTP surface (the JSON API,
//! the MCP transport and the app shell) and around the JSON API's own router,
//! for a router built without the daemon. The second one finds the request
//! already tagged and does nothing.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::IntoResponse as _;
use axum::response::Response;
use crystalline_core::log_limit::OncePer;
use crystalline_core::metrics;
use crystalline_engine::request_id::{self, RequestFacts};
use futures::FutureExt as _;
use http::{HeaderValue, StatusCode};
use tracing::Instrument as _;

/// The 503 refusals already named, per route.
static REFUSED: LazyLock<OncePer> = LazyLock::new(OncePer::default);

/// What a failed answer had as its cause, beyond what the caller is told.
/// Set on the response by [`crate::ApiError`] for a 5xx; logged by [`tag`].
#[derive(Clone, Debug)]
pub struct FailureCause(pub String);

/// The route a request that matched none is logged and measured under.
pub const UNMATCHED: &str = "unmatched";

/// The middleware: see the module docs. Apply it with
/// `axum::middleware::from_fn(tag)`.
pub async fn tag(mut request: Request, next: Next) -> Response {
    if request.extensions().get::<Arc<RequestFacts>>().is_some() {
        return next.run(request).await;
    }
    // Only read while metrics are on.
    let arrived = metrics::on().then(|| {
        (
            Instant::now(),
            crate::auth::forwarded_https(request.headers()),
        )
    });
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
    let served_request =
        request_id::within(Some(facts.clone()), next.run(request)).instrument(span.clone());
    let mut response = match AssertUnwindSafe(served_request).catch_unwind().await {
        Ok(response) => response,
        // Built inside the request's scope, so the sentence names the same
        // id as the header and the log line.
        Err(payload) => {
            let payload = request_id::panic_payload(&*payload);
            request_id::within(Some(facts.clone()), async move {
                crate::ApiError::hidden(format!("the request stopped unexpectedly: {payload}"))
                    .into_response()
            })
            .instrument(span.clone())
            .await
        }
    };
    if let Ok(value) = HeaderValue::from_str(facts.id()) {
        response.headers_mut().insert(request_id::HEADER, value);
    }
    let status = response.status();
    let cause = response.extensions().get::<FailureCause>().cloned();
    let route = facts.route();
    if let (Some(route), Some((start, https))) = (&route, arrived) {
        metrics::http_request(
            facts.method(),
            route,
            status.as_u16(),
            https,
            start.elapsed(),
        );
    }
    // A failure of the JSON API, the MCP transport or the control route is a
    // routed request or an error with a cause. A 503 of `/ready` while the
    // instance waits, or of the app shell with no bundle, is neither, and a
    // probe that asks every few seconds must not fill the log with ERROR
    // lines.
    let served = cause.is_some() || route.is_some();
    let route = route.unwrap_or_else(|| UNMATCHED.to_string());
    let account = facts.account();
    let _inside = span.enter();
    if status == StatusCode::SERVICE_UNAVAILABLE && served {
        let error = cause.map_or_else(|| format!("answered {status}"), |cause| cause.0);
        if let Some(suppressed) = REFUSED.decide_now(&route) {
            tracing::warn!(
                request_id = facts.id(),
                method = facts.method(),
                route,
                status = status.as_u16(),
                account,
                error,
                suppressed,
                "request refused"
            );
        } else {
            tracing::debug!(
                request_id = facts.id(),
                method = facts.method(),
                route,
                status = status.as_u16(),
                account,
                error,
                "request refused"
            );
        }
    } else if status.is_server_error() && served {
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

/// Records the matched route ([`UNMATCHED`] for an unknown path) and the
/// account on the current request, if it is tagged. Called by the auth guard,
/// which runs once routing is done.
pub(crate) fn note(request: &Request, account: Option<&str>) {
    let Some(facts) = request.extensions().get::<Arc<RequestFacts>>() else {
        return;
    };
    let matched = request.extensions().get::<axum::extract::MatchedPath>();
    facts.set_route(matched.map_or(UNMATCHED, |route| route.as_str()));
    if let Some(account) = account {
        facts.set_account(account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Extension;
    use axum::Router;
    use axum::body::Body;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use crystalline_core::metrics::Options;
    use crystalline_core::metrics::testing::{Recording, record_all};
    use std::sync::Mutex;
    use tower_service::Service as _;

    /// Collects what a test's subscriber writes.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        fn lines(&self) -> Vec<String> {
            String::from_utf8(self.0.lock().unwrap().clone())
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    fn router() -> Router {
        Router::new()
            .route(
                "/panics",
                get(|| async {
                    if std::hint::black_box(true) {
                        panic!("the handler broke");
                    }
                    "never"
                }),
            )
            .route(
                "/busy",
                get(
                    |Extension(facts): Extension<Arc<RequestFacts>>| async move {
                        facts.set_route("/busy-for-the-503-test");
                        crate::ApiError::service_unavailable("The server is busy.").into_response()
                    },
                ),
            )
            .layer(axum::middleware::from_fn(tag))
    }

    async fn call(path: &str) -> Response {
        router()
            .call(
                Request::get(path)
                    .body(Body::empty())
                    .expect("a static request"),
            )
            .await
            .expect("the router answers")
    }

    fn capture() -> (Sink, tracing::subscriber::DefaultGuard) {
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish();
        (sink, tracing::subscriber::set_default(subscriber))
    }

    /// A handler that panics answers a hidden 500 that names the request's
    /// own id, in the header and in the body, and logs one ERROR line.
    #[tokio::test]
    async fn a_panic_answers_a_500_with_the_requests_own_id() {
        let (logs, _guard) = capture();
        let response = call("/panics").await;
        assert_eq!(response.status(), http::StatusCode::INTERNAL_SERVER_ERROR);
        let id = response
            .headers()
            .get(request_id::HEADER)
            .expect("the answer names its request")
            .to_str()
            .unwrap()
            .to_string();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["request_id"], id.as_str());
        assert_eq!(body["detail"], request_id::sentence(&id));
        let failed: Vec<String> = logs
            .lines()
            .into_iter()
            .filter(|line| line.contains("request failed"))
            .collect();
        assert_eq!(failed.len(), 1, "{failed:#?}");
        assert!(failed[0].starts_with("ERROR"), "{}", failed[0]);
        assert!(failed[0].contains("the handler broke"), "{}", failed[0]);
        assert!(failed[0].contains(&id), "{}", failed[0]);
    }

    /// A 503 is a refusal the server chose (a cap, a limiter, a busy pool):
    /// a rate-limited WARN per route, never an ERROR per request.
    #[tokio::test]
    async fn a_503_logs_one_warning_per_route_and_no_error() {
        let (logs, _guard) = capture();
        for _ in 0..3 {
            let response = call("/busy").await;
            assert_eq!(response.status(), http::StatusCode::SERVICE_UNAVAILABLE);
            assert!(response.headers().get(request_id::HEADER).is_some());
        }
        let lines = logs.lines();
        assert!(
            !lines.iter().any(|line| line.starts_with("ERROR")),
            "{lines:#?}"
        );
        let warned: Vec<&String> = lines
            .iter()
            .filter(|line| {
                line.trim_start().starts_with("WARN") && line.contains("request refused")
            })
            .collect();
        assert_eq!(warned.len(), 1, "{lines:#?}");
        assert!(warned[0].contains("status=503"), "{}", warned[0]);
        assert!(warned[0].contains("The server is busy."), "{}", warned[0]);
    }

    /// What the guard of the JSON API does once a request is routed.
    async fn noted(request: Request, next: Next) -> Response {
        note(&request, None);
        next.run(request).await
    }

    /// The API behind its guard, a probe and the app shell beside it, and the
    /// layer applied twice, as the daemon has them.
    fn served() -> Router {
        let routes = Router::new()
            .route(
                "/panics",
                get(|| async {
                    if std::hint::black_box(true) {
                        panic!("the handler broke");
                    }
                    "never"
                }),
            )
            .route("/items/{item}", axum::routing::any(|| async { "an item" }))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(axum::middleware::from_fn(noted));
        let api = Router::new()
            .fallback_service(routes)
            .layer(axum::middleware::from_fn(tag));
        Router::new()
            .route("/ready", get(|| async { "ready" }))
            .nest("/api/v1", api)
            .fallback(|| async { "the app" })
            .layer(axum::middleware::from_fn(tag))
    }

    /// Send one request and answer its status.
    async fn send(method: &str, path: &str, header: Option<(&str, &str)>) -> u16 {
        let mut request = Request::builder().method(method).uri(path);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let request = request.body(Body::empty()).unwrap();
        served().call(request).await.unwrap().status().as_u16()
    }

    fn recording() -> Recording {
        record_all(Options { domains: false })
    }

    /// The method, route, status and scheme of every measured request.
    fn measured(recording: &Recording) -> Vec<[String; 4]> {
        recording
            .points("http.server.request.duration")
            .into_iter()
            .map(|point| {
                assert!((0.0..60.0).contains(&point.value), "{point:?}");
                let names = point.tags.iter().map(|(name, _)| *name);
                let expected = [
                    "http.request.method",
                    "http.route",
                    "http.response.status_code",
                    "url.scheme",
                ];
                assert!(names.eq(expected), "{point:?}");
                let values: Vec<String> = point.tags.into_iter().map(|(_, value)| value).collect();
                values.try_into().unwrap()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_routed_request_is_measured_once() {
        let recording = recording();
        assert_eq!(send("GET", "/api/v1/panics", None).await, 500);
        assert_eq!(measured(&recording), [["GET", "/panics", "500", "http"]]);
        // The template, not the path with its values.
        assert_eq!(send("GET", "/api/v1/items/ada", None).await, 200);
        assert_eq!(
            measured(&recording)[1..],
            [["GET", "/items/{item}", "200", "http"]]
        );
    }

    #[tokio::test]
    async fn a_probe_and_an_app_file_are_not_measured() {
        let recording = recording();
        for path in ["/ready", "/assets/app.js"] {
            assert_eq!(send("GET", path, None).await, 200, "{path}");
        }
        assert!(measured(&recording).is_empty());
    }

    #[tokio::test]
    async fn an_unknown_api_path_is_unmatched() {
        let recording = recording();
        for path in ["/api/v1/x7f2/ada", "/api/v1/items"] {
            assert_eq!(send("GET", path, None).await, 404, "{path}");
        }
        let unmatched = ["GET", "unmatched", "404", "http"];
        assert_eq!(measured(&recording), [unmatched, unmatched]);
    }

    #[tokio::test]
    async fn an_unknown_method_is_other() {
        let recording = recording();
        let known = [
            "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE",
        ];
        for method in known.into_iter().chain(["BREW", "get"]) {
            assert_eq!(send(method, "/api/v1/items/1", None).await, 200, "{method}");
        }
        let methods: Vec<String> = measured(&recording)
            .into_iter()
            .map(|[method, ..]| method)
            .collect();
        assert_eq!(methods[..known.len()], known);
        assert_eq!(methods[known.len()..], ["_OTHER", "_OTHER"]);
    }

    #[tokio::test]
    async fn the_scheme_follows_the_forwarded_header() {
        let recording = recording();
        for (header, scheme) in [
            (None, "http"),
            (Some(("x-forwarded-proto", "http")), "http"),
            (Some(("x-forwarded-proto", "https")), "https"),
            (Some(("forwarded", "for=192.0.2.1;proto=https")), "https"),
        ] {
            send("GET", "/api/v1/items/1", header).await;
            let last = measured(&recording).pop().expect("the request is measured");
            assert_eq!(last[3], scheme, "{header:?}");
        }
    }
}
