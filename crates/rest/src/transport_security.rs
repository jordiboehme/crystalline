//! `Strict-Transport-Security` on every answer that went out over https.
//!
//! Crystalline terminates no TLS itself: a terminator in front of it does, and
//! says so with `X-Forwarded-Proto: https` or `Forwarded: proto=https`. The
//! session cookie's `Secure` flag already reads that signal
//! (`auth::forwarded_https`); this layer reads the same one and tells
//! the browser to use https for this host from now on, so a later visit cannot
//! be downgraded to plain http before the cookie is sent.
//!
//! The header goes out when either signal says the request came over https:
//!
//! * a forwarded-protocol header says `https`, or
//! * the request names the host of `service.public_url` and that url is
//!   `https`, and no forwarded-protocol header says otherwise.
//!
//! It never goes out for a loopback `Host` (a browser on this machine talks
//! plain http to the daemon, and pinning `localhost` to https would break every
//! other local service on it), and never for a request with no https signal at
//! all. A browser ignores the header on a plain http answer anyway, so the
//! rules above are about not claiming https where there is none, not about
//! safety.
//!
//! The value is `max-age=31536000` (one year) with no `includeSubDomains` and
//! no `preload`: the operator's other hosts under the same domain are not this
//! instance's to pin.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::oauth::AllowedHost;

/// The `Strict-Transport-Security` value: one year, this host only.
pub const HSTS_VALUE: &str = "max-age=31536000";

/// When to send `Strict-Transport-Security`. Built once at startup from
/// `service.public_url`.
#[derive(Clone, Debug, Default)]
pub struct TransportSecurity {
    /// The host of `service.public_url` when that url is `https`.
    public_https_host: Option<AllowedHost>,
}

impl TransportSecurity {
    /// The rule for this `service.public_url`. A url that is not `https`, or
    /// does not parse, adds nothing: the forwarded-protocol signal still
    /// counts.
    pub fn new(public_url: Option<&str>) -> TransportSecurity {
        let public_https_host = public_url
            .and_then(|url| url::Url::parse(url.trim()).ok())
            .filter(|url| url.scheme() == "https")
            .and_then(|url| {
                let host = url.host_str()?.to_string();
                AllowedHost::entry(&match url.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host,
                })
            });
        TransportSecurity { public_https_host }
    }

    /// Whether a request with these headers (and this URI authority, the
    /// fallback for a request that carries its host there) gets the header.
    pub fn applies(&self, headers: &HeaderMap, authority: Option<&str>) -> bool {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .or(authority)
            .map(str::trim)
            .filter(|host| !host.is_empty());
        // No host is no browser, and a loopback host is a browser on this
        // machine: neither is pinned.
        let Some(host) = host else {
            return false;
        };
        if crate::auth::host_is_loopback(host) {
            return false;
        }
        if crate::auth::forwarded_https(headers) {
            return true;
        }
        // A proxy that says the hop was plain http is believed over the
        // configured url: the browser is not on https for this request.
        if forwarded_proto_named(headers) {
            return false;
        }
        self.public_https_host.as_ref().is_some_and(|public| {
            AllowedHost::arriving(host).is_some_and(|arrived| public.covers(&arrived))
        })
    }
}

/// Whether any forwarded-protocol header is present, whatever it says.
fn forwarded_proto_named(headers: &HeaderMap) -> bool {
    headers.contains_key("x-forwarded-proto")
        || headers
            .get_all(header::FORWARDED)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|raw| {
                raw.split([',', ';']).any(|part| {
                    part.split_once('=')
                        .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("proto"))
                })
            })
}

/// The middleware: answer as usual, then add `Strict-Transport-Security` when
/// [`TransportSecurity::applies`]. A header the inner service already set is
/// left alone.
pub async fn hsts(State(rule): State<TransportSecurity>, request: Request, next: Next) -> Response {
    let applies = rule.applies(
        request.headers(),
        request.uri().authority().map(|a| a.as_str()),
    );
    let mut response = next.run(request).await;
    if applies {
        response
            .headers_mut()
            .entry(header::STRICT_TRANSPORT_SECURITY)
            .or_insert(HeaderValue::from_static(HSTS_VALUE));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    #[test]
    fn a_forwarded_https_hop_gets_the_header() {
        let rule = TransportSecurity::new(None);
        assert!(rule.applies(
            &headers(&[("host", "kb.example.com"), ("x-forwarded-proto", "https")]),
            None
        ));
        assert!(rule.applies(
            &headers(&[
                ("host", "kb.example.com"),
                ("forwarded", "for=1.2.3.4;proto=https")
            ]),
            None
        ));
    }

    #[test]
    fn plain_http_gets_no_header() {
        let rule = TransportSecurity::new(None);
        // A LAN address on plain http: no https signal at all.
        assert!(!rule.applies(&headers(&[("host", "10.0.0.5:7411")]), None));
        assert!(!rule.applies(
            &headers(&[("host", "kb.example.com"), ("x-forwarded-proto", "http")]),
            None
        ));
        // An http public url is no https signal either.
        let rule = TransportSecurity::new(Some("http://kb.example.com"));
        assert!(!rule.applies(&headers(&[("host", "kb.example.com")]), None));
    }

    #[test]
    fn loopback_never_gets_the_header() {
        let rule = TransportSecurity::new(Some("https://localhost"));
        for host in [
            "localhost:7411",
            "127.0.0.1:7411",
            "[::1]:7411",
            "LOCALHOST",
        ] {
            assert!(
                !rule.applies(
                    &headers(&[("host", host), ("x-forwarded-proto", "https")]),
                    None
                ),
                "{host}"
            );
            assert!(!rule.applies(&headers(&[("host", host)]), None), "{host}");
        }
    }

    #[test]
    fn an_https_public_url_covers_requests_to_its_host() {
        let rule = TransportSecurity::new(Some("https://kb.example.com/crystalline"));
        assert!(rule.applies(&headers(&[("host", "kb.example.com")]), None));
        assert!(rule.applies(&headers(&[("host", "kb.example.com:443")]), None));
        // Another host is not the public url, so nothing says it is https.
        assert!(!rule.applies(&headers(&[("host", "10.0.0.5:7411")]), None));
        // A proxy that says the hop was plain http wins over the setting.
        assert!(!rule.applies(
            &headers(&[("host", "kb.example.com"), ("x-forwarded-proto", "http")]),
            None
        ));
    }

    #[test]
    fn the_uri_authority_stands_in_for_a_missing_host() {
        let rule = TransportSecurity::new(Some("https://kb.example.com"));
        assert!(rule.applies(&headers(&[]), Some("kb.example.com")));
        assert!(!rule.applies(&headers(&[]), None), "no host is no browser");
    }

    #[test]
    fn the_value_pins_this_host_only() {
        assert_eq!(HSTS_VALUE, "max-age=31536000");
        assert!(!HSTS_VALUE.contains("includeSubDomains"));
        assert!(!HSTS_VALUE.contains("preload"));
    }

    #[tokio::test]
    async fn the_layer_adds_the_header_only_where_it_applies() {
        use tower_service::Service;
        let mut app = axum::Router::new()
            .route("/x", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(
                TransportSecurity::new(None),
                hsts,
            ));
        let request = |proto: &str| {
            axum::http::Request::builder()
                .uri("/x")
                .header("host", "kb.example.com")
                .header("x-forwarded-proto", proto)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let secure = app.call(request("https")).await.unwrap();
        assert_eq!(
            secure
                .headers()
                .get(header::STRICT_TRANSPORT_SECURITY)
                .unwrap(),
            HSTS_VALUE
        );
        let plain = app.call(request("http")).await.unwrap();
        assert!(
            plain
                .headers()
                .get(header::STRICT_TRANSPORT_SECURITY)
                .is_none()
        );
    }
}
