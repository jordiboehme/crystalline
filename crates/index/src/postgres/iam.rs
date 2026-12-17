//! RDS IAM database authentication (`database.iam_auth`).
//!
//! With IAM on, the password of every Postgres connection is a token: a SigV4
//! presigned URL for the action `connect` of the service `rds-db`, signed
//! locally with the process's AWS credentials. No AWS API is called to make
//! it; only the credential chain talks to AWS (EKS Pod Identity, IRSA's STS
//! call or IMDS). A token is good for 15 minutes and only while the
//! credentials that signed it are, and RDS checks it only when a connection
//! opens, so an open session outlives it.
//!
//! The token itself is a credential. It is never logged, formatted or put
//! into an error or a status value; the hand-written `Debug` impls here show
//! the signing host, port, user and Region only.
//!
//! [`token_at`] follows the token generator of aws-sdk-rds 1.171.0
//! (`src/auth_token.rs`) exactly, and its tests carry that crate's golden
//! vectors.

// Wired into the connect path by the next change.
#![cfg_attr(not(test), allow(dead_code))]

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{self, SignableBody, SignableRequest, SigningSettings};
use aws_sigv4::sign::v4;
use aws_smithy_runtime_api::client::identity::Identity;
use sqlx::postgres::{PgConnectOptions, PgSslMode};

use crate::error::{IndexError, Result};

/// The action the token allows.
const ACTION: &str = "connect";

/// The service name the token is signed for.
const SERVICE: &str = "rds-db";

/// How long a token is good for at most: RDS accepts no more than 900 s.
pub(crate) const TOKEN_LIFETIME: Duration = Duration::from_secs(900);

/// The IAM token for `user` on `host:port` in `region`, signed with
/// `credentials` at `time`: the presigned URL without its `https://`.
///
/// `host` must be a host name, an IPv4 address or an IPv6 address in
/// brackets, with no port. The user is encoded byte by byte (everything but
/// the RFC 3986 unreserved characters becomes `%XX`), so the whole of it is
/// signed and sent as one `DBUser` value.
pub(crate) fn token_at(
    host: &str,
    port: u16,
    user: &str,
    region: &str,
    credentials: &Credentials,
    time: SystemTime,
) -> Result<String> {
    if !is_valid_host(host) {
        return Err(IndexError::Invalid(format!(
            "the RDS IAM signing host '{host}' is not a host: it must be a host name, an IPv4 address or an IPv6 address in brackets such as [::1], without a port"
        )));
    }
    let identity: Identity = credentials.clone().into();
    let mut settings = SigningSettings::default();
    settings.expires_in = Some(TOKEN_LIFETIME);
    settings.signature_location = http_request::SignatureLocation::QueryParams;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name(SERVICE)
        .time(time)
        .settings(settings)
        .build()
        .map_err(|e| IndexError::Invalid(format!("could not sign the RDS IAM token: {e}")))?;
    // Sign the URL as `url` writes it, since that is what the token carries:
    // `url` lowercases the host and rewrites IP addresses, and SigV4 signs
    // the host as written.
    let mut url = url::Url::parse(&format!(
        "https://{host}:{port}/?Action={ACTION}&DBUser={}",
        encode_query_value(user)
    ))
    .map_err(|e| IndexError::Invalid(format!("could not sign the RDS IAM token: {e}")))?;
    let request = SignableRequest::new(
        "GET",
        url.as_str(),
        std::iter::empty(),
        SignableBody::empty(),
    )
    .map_err(|e| IndexError::Invalid(format!("could not sign the RDS IAM token: {e}")))?;
    let (instructions, _signature) = http_request::sign(request, &params.into())
        .map_err(|e| IndexError::Invalid(format!("could not sign the RDS IAM token: {e}")))?
        .into_parts();
    for (name, value) in instructions.params() {
        url.query_pairs_mut().append_pair(name, value);
    }
    Ok(url.to_string().split_off("https://".len()))
}

/// Whether `host` is a DNS name, an IPv4 address or an IPv6 address in
/// brackets, and parses as a URL host (which refuses names that end in a
/// number but are no IPv4 address, such as `1.2.3.4.5`).
pub(crate) fn is_valid_host(host: &str) -> bool {
    let name_or_ip = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(ipv6) => ipv6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        }
    };
    name_or_ip && url::Host::parse(host).is_ok()
}

/// Percent-encode everything in `value` except the RFC 3986 unreserved
/// characters, the way SigV4 encodes a query value when it signs.
fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The Region in an RDS host name, or `None` when it names none.
///
/// The label right before `rds` is looked at first (an instance, an Aurora
/// cluster, an RDS Proxy, the old China form), then the label right after it
/// (today's China form, GovCloud). A label counts only when it is shaped
/// like a Region (`[a-z]{2,}(-[a-z]+)+-[0-9]+`), so the Aurora Global
/// Database endpoint (`<name>.global-<id>.global.rds.amazonaws.com`) and a
/// custom DNS name give `None`. Case does not matter and a trailing dot is
/// allowed.
pub(crate) fn region_from_host(host: &str) -> Option<String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let rds: Vec<usize> = (0..labels.len()).filter(|&i| labels[i] == "rds").collect();
    let before = rds
        .iter()
        .filter_map(|&i| i.checked_sub(1).map(|j| labels[j]))
        .find(|l| is_region_shaped(l));
    let after = || {
        rds.iter()
            .filter_map(|&i| labels.get(i + 1).copied())
            .find(|l| is_region_shaped(l))
    };
    before.or_else(after).map(str::to_string)
}

/// Whether `label` looks like a Region: `[a-z]{2,}(-[a-z]+)+-[0-9]+`.
fn is_region_shaped(label: &str) -> bool {
    let parts: Vec<&str> = label.split('-').collect();
    if parts.len() < 3 {
        return false;
    }
    let (first, rest) = (parts[0], &parts[1..]);
    let (last, middle) = rest.split_last().expect("at least two parts");
    first.len() >= 2
        && first.bytes().all(|b| b.is_ascii_lowercase())
        && middle
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
        && !last.is_empty()
        && last.bytes().all(|b| b.is_ascii_digit())
}

/// Check that the database URL fits IAM sign-in, read the way a connect reads
/// it (`opts` is `PgConnectOptions::from_str(url)`, so `PGSSLMODE` and the
/// defaults are in it). Refused: no user in the URL (neither userinfo nor
/// `?user=`), a password in the URL (userinfo or `?password=`), a Unix
/// socket, and an `sslmode` other than `verify-ca` or `verify-full`.
///
/// `require` is refused too: it accepts any certificate, and the token is a
/// bearer credential good for up to 15 minutes from any address.
///
/// The messages never repeat the URL.
pub(crate) fn check_iam_target(url: &str, opts: &PgConnectOptions) -> Result<()> {
    let parsed = url::Url::parse(url).map_err(|_| {
        IndexError::Invalid(
            "database.iam_auth: the database URL does not parse, so its user cannot be read"
                .to_string(),
        )
    })?;
    let query_has = |key: &str| parsed.query_pairs().any(|(k, _)| k == key);
    if parsed.username().is_empty() && !query_has("user") {
        return Err(IndexError::Invalid(
            "database.iam_auth needs the database user in the URL, for example postgres://crystalline@<endpoint>:5432/<db>: the IAM token is signed for that user"
                .to_string(),
        ));
    }
    if parsed.password().is_some() || query_has("password") {
        return Err(IndexError::Invalid(
            "database.iam_auth: remove the password from the database URL, the IAM token is the password"
                .to_string(),
        ));
    }
    if opts.get_socket().is_some() {
        return Err(IndexError::Invalid(
            "database.iam_auth needs a TCP connection to the RDS endpoint, not a Unix socket"
                .to_string(),
        ));
    }
    if skips_tls_check(opts.get_username()) {
        return Ok(());
    }
    match opts.get_ssl_mode() {
        PgSslMode::VerifyCa | PgSslMode::VerifyFull => Ok(()),
        other => Err(IndexError::Invalid(format!(
            "database.iam_auth needs sslmode=verify-full in the database URL, with sslrootcert=<file> naming the RDS CA bundle (or verify-ca when the URL host is no RDS endpoint): sslmode={} does not check the server's certificate, so a machine on the path could take the token",
            ssl_mode_word(other)
        ))),
    }
}

/// The URL spelling of `mode`.
fn ssl_mode_word(mode: PgSslMode) -> &'static str {
    match mode {
        PgSslMode::Disable => "disable",
        PgSslMode::Allow => "allow",
        PgSslMode::Prefer => "prefer",
        PgSslMode::Require => "require",
        PgSslMode::VerifyCa => "verify-ca",
        PgSslMode::VerifyFull => "verify-full",
    }
}

/// Whether the test seam skips the `sslmode` check for `user`; never in a
/// build without the seam.
#[cfg(any(test, feature = "testing"))]
fn skips_tls_check(user: &str) -> bool {
    testing::fixed_token(user).is_some()
}

#[cfg(not(any(test, feature = "testing")))]
fn skips_tls_check(_user: &str) -> bool {
    false
}

/// The test seam: a fixed token for one database user, so a test can sign in
/// to a local Postgres that has a role whose password is that token.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static FIXED: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

    /// Sign every IAM token for the database user `user` with `token`
    /// instead of AWS. The `sslmode` check is skipped for that user as well,
    /// because a local test database has no TLS. Keyed by user, so tests
    /// that run in one process do not see each other's tokens.
    pub fn use_fixed_token(user: &str, token: &str) {
        FIXED
            .lock()
            .expect("fixed tokens")
            .insert(user.to_string(), token.to_string());
    }

    /// The fixed token of `user`, if a test set one.
    pub(crate) fn fixed_token(user: &str) -> Option<String> {
        FIXED.lock().expect("fixed tokens").get(user).cloned()
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    /// 2024-08-26T22:00:00Z, the time of the reference vectors.
    fn reference_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_724_709_600)
    }

    fn reference_credentials() -> Credentials {
        Credentials::new("akid", "secret", None, None, "test")
    }

    fn reference_token(user: &str) -> String {
        token_at(
            "prod-instance.us-east-1.rds.amazonaws.com",
            3306,
            user,
            "us-east-1",
            &reference_credentials(),
            reference_time(),
        )
        .unwrap()
    }

    /// The two golden tokens of aws-sdk-rds 1.171.0's tests.
    #[test]
    fn the_token_matches_the_reference_vectors() {
        assert!(
            reference_token("peccy")
                == "prod-instance.us-east-1.rds.amazonaws.com:3306/?Action=connect&DBUser=peccy&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=akid%2F20240826%2Fus-east-1%2Frds-db%2Faws4_request&X-Amz-Date=20240826T220000Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=dd0cba843009474347af724090233265628ace491ea17ce3eb3da098b983ad89",
            "the token for peccy differs from the reference"
        );
        assert!(
            reference_token("jane.doe~1@example.com")
                == "prod-instance.us-east-1.rds.amazonaws.com:3306/?Action=connect&DBUser=jane.doe~1%40example.com&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=akid%2F20240826%2Fus-east-1%2Frds-db%2Faws4_request&X-Amz-Date=20240826T220000Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=3e2137be167fc67421bd390ea91e3a3b78d87ce065570df861f06f79dea66ed0",
            "the token for the encoded user differs from the reference"
        );
    }

    /// A user with characters that mean something in a query string is one
    /// `DBUser` value, encoded the way SigV4 encodes it.
    #[test]
    fn the_user_is_one_query_value() {
        let token = reference_token("a&b=c+d%e f~");
        let query = token.split_once('?').map(|(_, q)| q).unwrap_or_default();
        assert!(
            query.starts_with("Action=connect&DBUser=a%26b%3Dc%2Bd%25e%20f~&"),
            "the user is not encoded as one value"
        );
    }

    /// A host with a port, a scheme or a path is refused before signing.
    #[test]
    fn the_signing_host_must_be_a_host() {
        for ok in [
            "prod-instance.us-east-1.rds.amazonaws.com",
            "127.0.0.1",
            "[::1]",
        ] {
            assert!(is_valid_host(ok), "{ok}");
        }
        for bad in [
            "",
            "db:5432",
            "https://db",
            "db/x",
            "::1",
            "1.2.3.4.5",
            "a b",
        ] {
            assert!(!is_valid_host(bad), "{bad}");
            assert!(
                token_at(
                    bad,
                    5432,
                    "u",
                    "us-east-1",
                    &reference_credentials(),
                    reference_time()
                )
                .is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_region_is_read_from_rds_host_names() {
        for (host, region) in [
            // An instance.
            ("prod.abc123.us-east-1.rds.amazonaws.com", Some("us-east-1")),
            // An Aurora cluster and its reader endpoint.
            (
                "kb.cluster-abc123.eu-central-1.rds.amazonaws.com",
                Some("eu-central-1"),
            ),
            (
                "kb.cluster-ro-abc123.eu-central-1.rds.amazonaws.com",
                Some("eu-central-1"),
            ),
            // An RDS Proxy.
            (
                "kbproxy.proxy-abc123.ap-southeast-2.rds.amazonaws.com",
                Some("ap-southeast-2"),
            ),
            // Aurora Global Database: no Region in the name.
            ("kb.global-abc123.global.rds.amazonaws.com", None),
            // China, today's form and the old one.
            (
                "kb.abc123.rds.cn-northwest-1.amazonaws.com.cn",
                Some("cn-northwest-1"),
            ),
            (
                "kb.abc123.cn-north-1.rds.amazonaws.com.cn",
                Some("cn-north-1"),
            ),
            // GovCloud.
            ("kb.rds.us-gov-west-1.amazonaws.com", Some("us-gov-west-1")),
            // A trailing dot and upper case.
            (
                "prod.abc123.us-west-2.rds.amazonaws.com.",
                Some("us-west-2"),
            ),
            ("PROD.ABC123.US-WEST-2.RDS.AMAZONAWS.COM", Some("us-west-2")),
            // A custom name.
            ("db.example.com", None),
            ("rds.example.com", None),
            ("localhost", None),
        ] {
            assert_eq!(region_from_host(host).as_deref(), region, "{host}");
        }
    }

    fn opts(url: &str) -> PgConnectOptions {
        PgConnectOptions::from_str(url).unwrap()
    }

    fn check(url: &str) -> Result<()> {
        check_iam_target(url, &opts(url))
    }

    #[test]
    fn an_iam_url_names_the_user_and_verifies_the_server() {
        for ok in [
            "postgres://crystalline@db.example:5432/kb?sslmode=verify-full",
            "postgres://crystalline@db.example/kb?sslmode=verify-ca",
            // The `ssl-mode` spelling sqlx reads as well.
            "postgres://crystalline@db.example/kb?ssl-mode=verify-full",
            // The user as a query parameter.
            "postgres://db.example/kb?user=crystalline&sslmode=verify-full",
            // A percent-encoded user.
            "postgres://jane%40corp@db.example/kb?sslmode=verify-full",
            // No port: the port comes from `PGPORT` or the default, and the
            // signer reads it from the options, never from the URL text.
            "postgres://crystalline@db.example/kb?sslmode=verify-full",
        ] {
            check(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        assert_eq!(
            opts("postgres://jane%40corp@db.example/kb").get_username(),
            "jane@corp"
        );
    }

    #[test]
    fn an_iam_url_without_a_user_is_refused() {
        let err = check("postgres://db.example/kb?sslmode=verify-full")
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs the database user"), "{err}");
    }

    #[test]
    fn an_iam_url_with_a_password_is_refused_without_repeating_it() {
        for url in [
            "postgres://crystalline:hunter2@db.example/kb?sslmode=verify-full",
            "postgres://crystalline@db.example/kb?password=hunter2&sslmode=verify-full",
        ] {
            let err = check(url).unwrap_err().to_string();
            assert!(err.contains("remove the password"), "{err}");
            assert!(!err.contains("hunter2"), "{err}");
        }
    }

    #[test]
    fn an_iam_url_on_a_socket_is_refused() {
        let err = check("postgres://crystalline@%2Fvar%2Frun%2Fpostgresql/kb?sslmode=verify-full")
            .unwrap_err()
            .to_string();
        assert!(err.contains("Unix socket"), "{err}");
    }

    /// Every mode that does not verify the certificate is refused, `require`
    /// included, and the message names the mode and the fix.
    #[test]
    fn an_iam_url_that_does_not_verify_the_server_is_refused() {
        for mode in ["disable", "allow", "prefer", "require"] {
            let url = format!("postgres://crystalline@db.example/kb?sslmode={mode}");
            let err = check(&url).unwrap_err().to_string();
            assert!(err.contains(&format!("sslmode={mode} ")), "{err}");
            assert!(err.contains("sslmode=verify-full"), "{err}");
            assert!(err.contains("sslrootcert"), "{err}");
        }
    }
}
