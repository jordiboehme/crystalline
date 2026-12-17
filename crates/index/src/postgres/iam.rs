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

//!
//! One [`IamAuth`] per signing target (host, port, user, Region) lives for
//! the whole process in a registry ([`auth_for`]). It owns a thread,
//! `crystalline-rds-iam`, with a runtime of its own that does all the AWS
//! I/O: the first signing, the refresh every 5 minutes and the update of the
//! registered pools. A connect on any runtime only reads the cached token
//! under a lock; the first one waits for the first token, which the thread
//! gives up on after 10 s.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, SystemTime};

use aws_config::{BehaviorVersion, ConfigLoader, Region, SdkConfig};
use aws_credential_types::Credentials;
use aws_credential_types::provider::ProvideCredentials;
use aws_sigv4::http_request::{self, SignableBody, SignableRequest, SigningSettings};
use aws_sigv4::sign::v4;
use aws_smithy_runtime_api::client::identity::Identity;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio::sync::{oneshot, watch};

use super::session::{IamSettings, IamState};
use crate::error::{IndexError, Result};

/// The environment variable that sets the Region, named in the refusal when
/// none can be found.
pub(crate) const REGION_ENV: &str = "CRYSTALLINE_DATABASE_IAM_REGION";

/// How often a good token is replaced.
const REFRESH_EVERY: Duration = Duration::from_secs(300);

/// How long before a token's end the next one is signed at the latest.
const REFRESH_MARGIN: Duration = Duration::from_secs(120);

/// The shortest wait between two signings, so credentials that are about to
/// end do not make the thread sign without a pause.
const MIN_REFRESH: Duration = Duration::from_secs(5);

/// The wait after a failed signing.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// The wait after a failed signing when the token still in use ends sooner
/// than [`RETRY_AFTER`].
const RETRY_SOON: Duration = Duration::from_secs(1);

/// How long the first signing may take: a start does not hang on a
/// credentials endpoint that does not answer.
const FIRST_TOKEN_WAIT: Duration = Duration::from_secs(10);

/// How long a later signing may take.
const SIGN_WAIT: Duration = Duration::from_secs(60);

/// The error when the chain gives no credentials. The cause is logged, not
/// returned.
const NO_CREDENTIALS: &str = "No AWS credentials for RDS IAM authentication: give the pod an IAM role (EKS Pod Identity or IRSA) or set AWS credentials in the environment.";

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

/// Where the Region a token is signed for came from, for the log and the
/// status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RegionSource {
    /// `database.iam_region`.
    Setting,
    /// The RDS host name ([`region_from_host`]).
    Host,
    /// The AWS default chain (`AWS_REGION`, the profile, IMDS).
    Chain,
}

impl RegionSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RegionSource::Setting => "setting",
            RegionSource::Host => "host name",
            RegionSource::Chain => "AWS chain",
        }
    }
}

/// What a token is signed for. The Region is `None` when it is left to the
/// AWS chain, which is read on the signing thread.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    host: String,
    port: u16,
    user: String,
    region: Option<(String, RegionSource)>,
}

/// Every signer of this process, one per signing target. Kept for the life
/// of the process: a connect that comes back later (the owner's lock
/// session, a standby's poll, a pool's reconnect) finds a fresh token here
/// instead of signing again.
static REGISTRY: LazyLock<Mutex<HashMap<Key, Arc<IamAuth>>>> = LazyLock::new(Mutex::default);

/// The signer for a connection built with `opts` and `settings`, started on
/// first use. The host, port and user are the ones the connect uses (read
/// from `opts`, so `PGHOST`, `PGPORT` and `?user=` count), unless
/// `database.iam_host` overrides the host and port.
pub(crate) fn auth_for(settings: &IamSettings, opts: &PgConnectOptions) -> Result<Arc<IamAuth>> {
    let host = settings
        .host
        .clone()
        .unwrap_or_else(|| bracketed(opts.get_host()));
    let port = settings.port.unwrap_or_else(|| opts.get_port());
    let user = opts.get_username().to_string();
    if !is_valid_host(&host) {
        return Err(IndexError::Invalid(format!(
            "RDS IAM authentication: the signing host '{host}' is not a host name or an address; set database.iam_host to the RDS endpoint"
        )));
    }
    let region = settings
        .region
        .clone()
        .map(|r| (r, RegionSource::Setting))
        .or_else(|| region_from_host(&host).map(|r| (r, RegionSource::Host)));
    let key = Key {
        host,
        port,
        user,
        region,
    };
    let mut registry = REGISTRY.lock().expect("the RDS IAM registry");
    if let Some(auth) = registry.get(&key) {
        return Ok(auth.clone());
    }
    let source = source_for(&key.user);
    let auth = IamAuth::start(key.clone(), source)?;
    registry.insert(key, auth.clone());
    Ok(auth)
}

/// The state of every signer of this process, for `status`.
pub(crate) fn states() -> Vec<IamState> {
    let registry = REGISTRY.lock().expect("the RDS IAM registry");
    let mut states: Vec<IamState> = registry.values().map(|a| a.state()).collect();
    states.sort_by(|a, b| (&a.host, a.port, &a.user).cmp(&(&b.host, b.port, &b.user)));
    states
}

/// `host` as a URL writes it: an IPv6 address in brackets.
fn bracketed(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// Where a signer gets its credentials.
enum Source {
    /// The AWS default chain, built on the signing thread. A `Fn`, so a
    /// load that was cut off (its time limit ran out) can start again from
    /// a new loader.
    Chain(Box<dyn Fn() -> ConfigLoader + Send>),
    /// A fixed token, from the test seam.
    #[cfg(any(test, feature = "testing"))]
    Fixed(String),
}

fn source_for(user: &str) -> Source {
    #[cfg(any(test, feature = "testing"))]
    if let Some(token) = testing::fixed_token(user) {
        return Source::Fixed(token);
    }
    let _ = user;
    Source::Chain(Box::new(|| aws_config::defaults(BehaviorVersion::latest())))
}

/// A token and how long it is good.
struct Token {
    value: String,
    good_until: SystemTime,
}

/// What the signing thread last found.
#[derive(Default)]
struct State {
    token: Option<Token>,
    /// The last signing error, cleared by the next good signing.
    last_error: Option<String>,
    /// How many signings were tried; `0` while the first one runs.
    attempts: u64,
    /// Whether the current streak of failures was logged.
    failing: bool,
    /// The Region the last good token was signed for.
    region: Option<(String, RegionSource)>,
    /// Whether the start line was logged.
    announced: bool,
}

/// The signer of one target: the current token, the pools that get each new
/// one, and the thread that refreshes them.
pub(crate) struct IamAuth {
    key: Key,
    state: Mutex<State>,
    /// Bumped after every signing, good or not; the first connects wait on it.
    published: watch::Sender<u64>,
    /// The writer pools and read pools to update, each with the life of the
    /// store that opened it: an entry whose `Weak` is dead is dropped.
    pools: Mutex<Vec<(Weak<()>, PgPool)>>,
    /// Dropped with this value, which ends the thread.
    _stop: oneshot::Sender<()>,
}

/// Shows where the token is signed for, never the token.
impl std::fmt::Debug for IamAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IamAuth")
            .field("host", &self.key.host)
            .field("port", &self.key.port)
            .field("user", &self.key.user)
            .field("region", &self.key.region)
            .finish_non_exhaustive()
    }
}

/// A good signing.
struct Signed {
    token: String,
    good_until: SystemTime,
    region: (String, RegionSource),
}

/// A failed signing: what the status and the errors say, and the cause for
/// the log only.
struct Failed {
    message: String,
    cause: Option<String>,
}

impl Failed {
    fn plain(message: impl Into<String>) -> Failed {
        Failed {
            message: message.into(),
            cause: None,
        }
    }
}

impl IamAuth {
    /// Start the signer of `key` and its thread.
    fn start(key: Key, source: Source) -> Result<Arc<IamAuth>> {
        let (stop, stopped) = oneshot::channel();
        let (published, _) = watch::channel(0);
        let auth = Arc::new(IamAuth {
            key,
            state: Mutex::new(State::default()),
            published,
            pools: Mutex::new(Vec::new()),
            _stop: stop,
        });
        let weak = Arc::downgrade(&auth);
        std::thread::Builder::new()
            .name("crystalline-rds-iam".to_string())
            .spawn(move || run(weak, source, stopped))
            .map_err(|e| {
                IndexError::db(format!(
                    "RDS IAM authentication: could not start the signing thread: {e}"
                ))
            })?;
        Ok(auth)
    }

    /// The current token, waiting for the first signing when none was tried
    /// yet. A token past its end is never handed out: the error names the
    /// last signing error instead.
    pub(crate) async fn token(&self) -> Result<String> {
        let mut seen = self.published.subscribe();
        loop {
            if let Some(answer) = self.current() {
                return answer;
            }
            // The sender lives as long as `self`, so this only fails if the
            // value is going away under us.
            if seen.changed().await.is_err() {
                return Err(IndexError::db(
                    "RDS IAM authentication: the signer stopped".to_string(),
                ));
            }
        }
    }

    /// The token when it is good, the error when a signing was tried and none
    /// is good, `None` while the first signing runs.
    fn current(&self) -> Option<Result<String>> {
        let st = self.state.lock().expect("the RDS IAM state");
        if let Some(token) = &st.token
            && token.good_until > SystemTime::now()
        {
            return Some(Ok(token.value.clone()));
        }
        if st.attempts == 0 {
            return None;
        }
        let why = st
            .last_error
            .clone()
            .unwrap_or_else(|| "the last token ended and no new one was signed".to_string());
        Some(Err(IndexError::db(format!(
            "RDS IAM authentication has no valid token for {}@{}:{}: {why}",
            self.key.user, self.key.host, self.key.port
        ))))
    }

    /// Give `pool` the current token now and every new one later, for as
    /// long as `alive` has a strong reference.
    pub(crate) fn register(&self, pool: &PgPool, alive: Weak<()>) {
        let mut pools = self.pools.lock().expect("the RDS IAM pools");
        if let Some(Ok(token)) = self.current() {
            set_password(pool, &token);
        }
        pools.push((alive, pool.clone()));
    }

    /// Hand `token` to every registered pool whose store is still open, and
    /// drop the others.
    fn apply_to_pools(&self, token: &str) {
        let mut pools = self.pools.lock().expect("the RDS IAM pools");
        pools.retain(|(alive, _)| alive.strong_count() > 0);
        for (_, pool) in pools.iter() {
            set_password(pool, token);
        }
    }

    /// Note the outcome of a signing and return how long to wait for the
    /// next one.
    fn record(&self, outcome: std::result::Result<Signed, Failed>) -> Duration {
        let now = SystemTime::now();
        let delay = match outcome {
            Ok(signed) => {
                let recovered = {
                    let mut st = self.state.lock().expect("the RDS IAM state");
                    st.attempts += 1;
                    st.last_error = None;
                    st.token = Some(Token {
                        value: signed.token.clone(),
                        good_until: signed.good_until,
                    });
                    if !st.announced {
                        st.announced = true;
                        tracing::info!(
                            host = %self.key.host,
                            port = self.key.port,
                            user = %self.key.user,
                            region = %signed.region.0,
                            region_from = signed.region.1.as_str(),
                            "RDS IAM database authentication is on"
                        );
                    }
                    st.region = Some(signed.region);
                    std::mem::take(&mut st.failing)
                };
                if recovered {
                    tracing::info!(
                        host = %self.key.host,
                        user = %self.key.user,
                        "RDS IAM signing works again"
                    );
                }
                // Before the publish, so a pool registered by a connect that
                // the publish wakes already finds the new token in place.
                self.apply_to_pools(&signed.token);
                next_refresh(now, signed.good_until)
            }
            Err(failed) => {
                let mut st = self.state.lock().expect("the RDS IAM state");
                st.attempts += 1;
                if !st.failing {
                    st.failing = true;
                    tracing::warn!(
                        host = %self.key.host,
                        port = self.key.port,
                        user = %self.key.user,
                        cause = failed.cause.as_deref().unwrap_or(""),
                        "RDS IAM signing failed, the last token stays in use while it is good: {}",
                        failed.message
                    );
                }
                st.last_error = Some(failed.message);
                retry_delay(now, st.token.as_ref().map(|t| t.good_until))
            }
        };
        self.published.send_modify(|n| *n += 1);
        delay
    }

    /// The state for `status`, with no token in it.
    fn state(&self) -> IamState {
        let st = self.state.lock().expect("the RDS IAM state");
        let region = st.region.clone().or_else(|| self.key.region.clone());
        IamState {
            host: self.key.host.clone(),
            port: self.key.port,
            user: self.key.user.clone(),
            region: region.as_ref().map(|r| r.0.clone()),
            region_source: region.map(|r| r.1.as_str()),
            good_until: st
                .token
                .as_ref()
                .map(|t| t.good_until)
                .filter(|g| *g > SystemTime::now()),
            last_error: st.last_error.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn pool_count(&self) -> usize {
        self.pools.lock().expect("the RDS IAM pools").len()
    }

    /// One good signing with `token`, as the thread records it.
    #[cfg(test)]
    pub(crate) fn refresh_with(&self, token: &str) {
        self.record(Ok(Signed {
            token: token.to_string(),
            good_until: SystemTime::now() + TOKEN_LIFETIME,
            region: ("test-region-1".to_string(), RegionSource::Setting),
        }));
    }
}

/// `pool`'s options with `token` as the password, for its next connects.
/// Nothing here formats the options.
fn set_password(pool: &PgPool, token: &str) {
    let opts = (*pool.connect_options()).clone().password(token);
    pool.set_connect_options(opts);
}

/// How long a token signed at `signed_at` with credentials that end at
/// `expiry` is good: 15 minutes, and never past the credentials.
pub(crate) fn good_until(signed_at: SystemTime, expiry: Option<SystemTime>) -> SystemTime {
    let full = signed_at + TOKEN_LIFETIME;
    match expiry {
        Some(e) if e < full => e,
        _ => full,
    }
}

/// When to sign again after a good signing: every 5 minutes, and at the
/// latest 2 minutes before the token ends, with a short floor.
pub(crate) fn next_refresh(now: SystemTime, good_until: SystemTime) -> Duration {
    let left = good_until.duration_since(now).unwrap_or(Duration::ZERO);
    REFRESH_EVERY
        .min(left.saturating_sub(REFRESH_MARGIN))
        .max(MIN_REFRESH)
}

/// When to sign again after a failure: in 30 s, or in 1 s when the token
/// still in use ends sooner than that.
pub(crate) fn retry_delay(now: SystemTime, good_until: Option<SystemTime>) -> Duration {
    match good_until.and_then(|g| g.duration_since(now).ok()) {
        Some(left) if left < RETRY_AFTER => RETRY_SOON,
        _ => RETRY_AFTER,
    }
}

/// Records a stop of the signing thread while its signer is still in use, so
/// a waiting connect gets an error instead of waiting forever.
struct ThreadExit(Weak<IamAuth>);

impl Drop for ThreadExit {
    fn drop(&mut self) {
        if let Some(auth) = self.0.upgrade() {
            auth.record(Err(Failed::plain("the RDS IAM signing thread stopped")));
        }
    }
}

/// The signing thread: sign, wait, sign again, until the signer is dropped.
fn run(weak: Weak<IamAuth>, source: Source, mut stopped: oneshot::Receiver<()>) {
    let exit = ThreadExit(weak.clone());
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            if let Some(auth) = weak.upgrade() {
                auth.record(Err(Failed::plain(format!(
                    "could not start the signing runtime: {e}"
                ))));
            }
            return;
        }
    };
    runtime.block_on(async {
        let mut signer = Signer {
            source: Some(source),
            sdk: None,
        };
        let mut wait = FIRST_TOKEN_WAIT;
        loop {
            let Some(auth) = weak.upgrade() else { break };
            let outcome = match tokio::time::timeout(wait, signer.sign(&auth.key)).await {
                Ok(outcome) => outcome,
                Err(_) => Err(Failed::plain(format!(
                    "no token within {} s: the AWS credentials endpoint did not answer",
                    wait.as_secs()
                ))),
            };
            wait = SIGN_WAIT;
            let delay = auth.record(outcome);
            drop(auth);
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = &mut stopped => break,
            }
        }
    });
    // A normal end: the signer is gone, nothing to record.
    drop(exit);
}

/// Signs tokens for one target with what its [`Source`] gives.
struct Signer {
    /// Where the chain comes from. Kept for good: a load cut off by its
    /// time limit leaves `sdk` empty, and the next signing loads again.
    source: Option<Source>,
    /// The loaded chain, kept for the next signings. Its credentials
    /// provider does not cache, so each signing asks it once.
    sdk: Option<SdkConfig>,
}

impl Signer {
    async fn sign(&mut self, key: &Key) -> std::result::Result<Signed, Failed> {
        #[cfg(any(test, feature = "testing"))]
        if let Some(Source::Fixed(token)) = &self.source {
            return Ok(Signed {
                token: token.clone(),
                good_until: SystemTime::now() + TOKEN_LIFETIME,
                region: key
                    .region
                    .clone()
                    .unwrap_or_else(|| ("test-region-1".to_string(), RegionSource::Setting)),
            });
        }
        if self.sdk.is_none() {
            let mut loader = match &self.source {
                Some(Source::Chain(loader)) => loader(),
                #[cfg(any(test, feature = "testing"))]
                Some(Source::Fixed(_)) => unreachable!("answered above"),
                None => return Err(Failed::plain("the AWS configuration was not loaded")),
            };
            if let Some((region, _)) = &key.region {
                loader = loader.region(Region::new(region.clone()));
            }
            self.sdk = Some(loader.load().await);
        }
        let sdk = self.sdk.as_ref().expect("loaded just above");
        let region = key
            .region
            .clone()
            .or_else(|| {
                sdk.region()
                    .map(|r| (r.as_ref().to_string(), RegionSource::Chain))
            })
            .ok_or_else(|| {
                Failed::plain(format!(
                    "No AWS Region for RDS IAM authentication: the host {} names none, so set {REGION_ENV} (database.iam_region) or AWS_REGION.",
                    key.host
                ))
            })?;
        let provider = sdk
            .credentials_provider()
            .ok_or_else(|| Failed::plain(NO_CREDENTIALS))?;
        let credentials = provider.provide_credentials().await.map_err(|e| Failed {
            message: NO_CREDENTIALS.to_string(),
            cause: Some(cause_chain(&e)),
        })?;
        let now = SystemTime::now();
        let token = token_at(&key.host, key.port, &key.user, &region.0, &credentials, now)
            .map_err(|e| Failed::plain(e.to_string()))?;
        Ok(Signed {
            token,
            good_until: good_until(now, credentials.expiry()),
            region,
        })
    }
}

/// An error's Display and its source chain on one line, for the log. The
/// SDK's errors carry no secrets.
fn cause_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        chain.push_str(": ");
        chain.push_str(&cause.to_string());
        source = cause.source();
    }
    chain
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

    /// A signer of its own (outside the registry) with a fixed token.
    fn fixed_auth(user: &str, token: &str) -> Arc<IamAuth> {
        IamAuth::start(
            Key {
                host: "db.example".to_string(),
                port: 5432,
                user: user.to_string(),
                region: Some(("eu-central-1".to_string(), RegionSource::Setting)),
            },
            Source::Fixed(token.to_string()),
        )
        .unwrap()
    }

    /// A pool that never connects, for the password swap.
    fn lazy_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(opts("postgres://iam_user@db.example:5432/kb"))
    }

    /// The password of `pool`'s next connects. Test only: nothing else may
    /// turn options into a URL, it carries the password.
    fn pool_password(pool: &PgPool) -> Option<String> {
        use sqlx::ConnectOptions;
        pool.connect_options().to_url_lossy().password().map(|p| {
            url::form_urlencoded::parse(format!("p={p}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default()
        })
    }

    fn signed(token: &str) -> Signed {
        Signed {
            token: token.to_string(),
            good_until: SystemTime::now() + TOKEN_LIFETIME,
            region: ("eu-central-1".to_string(), RegionSource::Setting),
        }
    }

    /// A registered pool gets the current token at once and each new one;
    /// a pool whose store is gone is dropped at the next refresh.
    #[tokio::test]
    async fn a_refresh_swaps_the_password_and_drops_closed_stores() {
        let auth = fixed_auth("iam_swap_user", "first-token");
        assert!(auth.token().await.unwrap() == "first-token");
        let pool = lazy_pool();
        let alive = Arc::new(());
        auth.register(&pool, Arc::downgrade(&alive));
        assert!(pool_password(&pool).as_deref() == Some("first-token"));
        auth.record(Ok(signed("second-token")));
        assert!(pool_password(&pool).as_deref() == Some("second-token"));
        assert!(auth.token().await.unwrap() == "second-token");
        assert_eq!(auth.pool_count(), 1);

        drop(alive);
        auth.record(Ok(signed("third-token")));
        assert_eq!(auth.pool_count(), 0, "the dropped store's pool is released");
    }

    /// A failed refresh keeps the token while it is good; once no good token
    /// is left a reader gets the error, never the old token.
    #[tokio::test]
    async fn a_failed_refresh_keeps_a_good_token_and_never_hands_out_a_dead_one() {
        let auth = fixed_auth("iam_fail_user", "good-token");
        assert!(auth.token().await.unwrap() == "good-token");
        let delay = auth.record(Err(Failed::plain("the agent did not answer")));
        assert_eq!(delay, RETRY_AFTER);
        assert!(auth.token().await.unwrap() == "good-token");
        assert_eq!(
            auth.state().last_error.as_deref(),
            Some("the agent did not answer")
        );
        auth.state
            .lock()
            .unwrap()
            .token
            .as_mut()
            .unwrap()
            .good_until = SystemTime::now() - Duration::from_secs(1);
        let err = auth.token().await.unwrap_err().to_string();
        assert!(err.contains("RDS IAM authentication"), "{err}");
        assert!(err.contains("the agent did not answer"), "{err}");
        assert!(!err.contains("good-token"), "{err}");
        assert!(auth.state().good_until.is_none());
    }

    #[test]
    fn the_token_lives_15_minutes_and_never_past_its_credentials() {
        let now = SystemTime::now();
        assert_eq!(good_until(now, None), now + TOKEN_LIFETIME);
        let late = now + Duration::from_secs(3600);
        assert_eq!(good_until(now, Some(late)), now + TOKEN_LIFETIME);
        let soon = now + Duration::from_secs(240);
        assert_eq!(good_until(now, Some(soon)), soon);
        // A full token is replaced every 5 minutes, one that ends in 4
        // minutes 2 minutes before its end, and one about to end after the
        // floor.
        assert_eq!(next_refresh(now, now + TOKEN_LIFETIME), REFRESH_EVERY);
        assert_eq!(next_refresh(now, soon), Duration::from_secs(120));
        assert_eq!(
            next_refresh(now, now + Duration::from_secs(60)),
            MIN_REFRESH
        );
        // After a failure: 30 s, or 1 s when the token ends sooner.
        assert_eq!(retry_delay(now, None), RETRY_AFTER);
        assert_eq!(retry_delay(now, Some(now + TOKEN_LIFETIME)), RETRY_AFTER);
        assert_eq!(
            retry_delay(now, Some(now + Duration::from_secs(10))),
            RETRY_SOON
        );
    }

    /// Credentials from the chain that end in 4 minutes give a token good
    /// for 4 minutes, refreshed 2 minutes before that. The chain is handed
    /// credentials and a Region, so nothing is asked of AWS.
    #[tokio::test]
    async fn credentials_that_end_soon_shorten_the_token() {
        let expiry = SystemTime::now() + Duration::from_secs(240);
        let credentials = Credentials::new("akid", "secret", None, Some(expiry), "test");
        let mut signer = Signer {
            source: Some(Source::Chain(Box::new(move || {
                aws_config::defaults(BehaviorVersion::latest())
                    .region(Region::new("eu-central-1"))
                    .credentials_provider(credentials.clone())
            }))),
            sdk: None,
        };
        let key = Key {
            host: "kb.abc.eu-central-1.rds.amazonaws.com".to_string(),
            port: 5432,
            user: "crystalline".to_string(),
            region: None,
        };
        let Ok(signed) = signer.sign(&key).await else {
            panic!("signing failed");
        };
        assert_eq!(signed.good_until, expiry);
        assert_eq!(
            signed.region,
            ("eu-central-1".to_string(), RegionSource::Chain)
        );
        assert!(signed.token.contains("X-Amz-Expires=900"));
        let delay = next_refresh(SystemTime::now(), signed.good_until);
        assert!(
            delay <= Duration::from_secs(120) && delay > Duration::from_secs(110),
            "{delay:?}"
        );
    }

    /// A first signing cut off by its time limit while the chain loads does
    /// not break the signer: the next signing loads the chain again and
    /// gives the real answer. Here the metadata endpoint first accepts and
    /// never answers, so the load hangs; then it is gone, so the chain
    /// finds no Region and the refusal names the variable.
    #[tokio::test]
    async fn a_load_cut_off_by_its_time_limit_loads_again_on_the_next_signing() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let mut signer = Signer {
            source: Some(Source::Chain(Box::new(move || {
                aws_config::defaults(BehaviorVersion::latest())
                    .env(aws_types::os_shim_internal::Env::from_slice(&[(
                        "AWS_EC2_METADATA_SERVICE_ENDPOINT",
                        Box::leak(endpoint.clone().into_boxed_str()),
                    )]))
                    .fs(aws_types::os_shim_internal::Fs::from_slice(&[]))
                    .credentials_provider(Credentials::new("akid", "secret", None, None, "test"))
            }))),
            sdk: None,
        };
        let key = Key {
            host: "db.example".to_string(),
            port: 5432,
            user: "crystalline".to_string(),
            region: None,
        };
        let cut = tokio::time::timeout(Duration::from_millis(300), signer.sign(&key)).await;
        assert!(cut.is_err(), "the first load hangs on the silent endpoint");
        assert!(signer.sdk.is_none());
        // The endpoint goes away: a connect is refused at once.
        drop(listener);
        let again = tokio::time::timeout(Duration::from_secs(60), signer.sign(&key))
            .await
            .expect("the second signing ends");
        let Err(failed) = again else {
            panic!("signed without a Region");
        };
        assert!(failed.message.contains(REGION_ENV), "{}", failed.message);
    }

    /// No Region anywhere: the refusal names the variable.
    #[tokio::test]
    async fn no_region_is_refused_naming_the_variable() {
        let mut signer = Signer {
            source: Some(Source::Chain(Box::new(|| {
                // An empty environment and file system and no IMDS, so the
                // chain of the machine running the test finds no Region.
                aws_config::defaults(BehaviorVersion::latest())
                    .env(aws_types::os_shim_internal::Env::from_slice(&[(
                        "AWS_EC2_METADATA_DISABLED",
                        "true",
                    )]))
                    .fs(aws_types::os_shim_internal::Fs::from_slice(&[]))
                    .credentials_provider(Credentials::new("akid", "secret", None, None, "test"))
            }))),
            sdk: None,
        };
        let key = Key {
            host: "db.example".to_string(),
            port: 5432,
            user: "crystalline".to_string(),
            region: None,
        };
        let Err(failed) = signer.sign(&key).await else {
            panic!("signed without a Region");
        };
        assert!(failed.message.contains(REGION_ENV), "{}", failed.message);
    }

    /// The signer, the target and the status say where the token is signed
    /// for, never the token.
    #[tokio::test]
    async fn debug_and_status_never_show_the_token() {
        let auth = fixed_auth("iam_debug_user", "secret-token-value");
        assert!(auth.token().await.unwrap() == "secret-token-value");
        let target = super::super::session::PgTarget {
            url: "postgres://iam_debug_user@db.example/kb?sslmode=verify-full".to_string(),
            schema: None,
            iam: Some(IamSettings::default()),
        };
        for shown in [
            format!("{auth:?}"),
            format!("{:?}", auth.state()),
            format!("{target:?}"),
        ] {
            assert!(!shown.contains("secret-token-value"), "{shown}");
        }
        assert!(format!("{auth:?}").contains("iam_debug_user"));
        assert!(auth.state().good_until.is_some());
    }

    /// The signing host and port are the ones the connect uses, read from
    /// the options (where `PGHOST` and `PGPORT` land), unless `iam_host`
    /// overrides them; the Region comes from the setting, then the host.
    #[test]
    fn the_signing_target_comes_from_the_options_and_the_overrides() {
        testing::use_fixed_token("iam_target_user", "unused");
        // A URL with no port: sqlx fills in PGPORT or 5432, as here.
        let o = opts("postgres://iam_target_user@kb.abc.us-west-2.rds.amazonaws.com/kb").port(6543);
        let auth = auth_for(&IamSettings::default(), &o).unwrap();
        assert_eq!(auth.key.host, "kb.abc.us-west-2.rds.amazonaws.com");
        assert_eq!(auth.key.port, 6543);
        assert_eq!(
            auth.key.region,
            Some(("us-west-2".to_string(), RegionSource::Host))
        );
        let tunnel = opts("postgres://iam_target_user@localhost:15432/kb");
        let auth = auth_for(
            &IamSettings {
                region: Some("eu-west-1".to_string()),
                host: Some("kb.abc.eu-west-1.rds.amazonaws.com".to_string()),
                port: Some(5432),
            },
            &tunnel,
        )
        .unwrap();
        assert_eq!(auth.key.host, "kb.abc.eu-west-1.rds.amazonaws.com");
        assert_eq!(auth.key.port, 5432);
        assert_eq!(
            auth.key.region,
            Some(("eu-west-1".to_string(), RegionSource::Setting))
        );
        // The same target finds the same signer.
        let again = auth_for(
            &IamSettings {
                region: Some("eu-west-1".to_string()),
                host: Some("kb.abc.eu-west-1.rds.amazonaws.com".to_string()),
                port: Some(5432),
            },
            &tunnel,
        )
        .unwrap();
        assert!(Arc::ptr_eq(&auth, &again));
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
        // No mode at all is sqlx's default, `prefer`, unless PGSSLMODE says
        // otherwise.
        if std::env::var_os("PGSSLMODE").is_none() {
            let err = check("postgres://crystalline@db.example/kb")
                .unwrap_err()
                .to_string();
            assert!(err.contains("sslmode=prefer "), "{err}");
        }
    }
}
