//! The one way a Postgres connection is opened: the index pool, the read
//! pool, the auth arm, the lock connection, the side channel, the standby and
//! the status probes all go through [`connect_options`] and either
//! [`connect_one`] or a pool whose `after_connect` runs [`prepare_session`].
//!
//! Every connection carries an `application_name` that names the database
//! owner key, the instance and the role ([`application_name`]), and TCP
//! keepalives as startup options. The lock connection also gets an
//! `idle_session_timeout` and a `statement_timeout`, and the side channel a
//! `statement_timeout`, set at connect through startup options, because a
//! `SET LOCAL` outside a transaction does nothing.
//!
//! When the options carry an [`OwnerFence`], every connection in the roles
//! `pool`, `read`, `auth` and `side` checks at connect that the recorded lock
//! session still holds the owner lock ([`HOLDS_KEY_SQL`]) and fails the
//! connect when it does not. sqlx reconnects a pool transparently, so the
//! check runs in the pool's `after_connect`: a reconnect cannot bypass it.

use std::str::FromStr;

use crystalline_core::config::{DatabaseBackend, DatabaseConfig};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use crate::error::{IndexError, Result};

/// The advisory lock id of `name` in `schema`: FNV-1a 64 over the schema
/// name, a NUL and the name, computed here so every instance and every build
/// agrees on it. Advisory locks belong to the database, not to a schema, so
/// the schema is part of the id: two schemas on one database (the test
/// suites, or two separate teams) never shut each other out.
pub fn lock_key(schema: Option<&str>, name: &str) -> i64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = FNV_OFFSET;
    let schema = schema.unwrap_or_default().as_bytes();
    for b in schema.iter().chain(&[0u8]).chain(name.as_bytes()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h as i64
}

/// The key of the lock the active instance holds on `schema`.
pub fn owner_key(schema: Option<&str>) -> i64 {
    lock_key(schema, "instance-owner")
}

/// What a connection is for. It is the last part of its `application_name`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PgRole {
    /// The owner's lock connection.
    Lock,
    /// The index store's pool.
    Pool,
    /// The index store's read connections.
    Read,
    /// The auth store's connections.
    Auth,
    /// The owner's side channel.
    Side,
    /// A standby waiting for the lock.
    Standby,
    /// A CLI command.
    Cli,
    /// A status probe.
    Probe,
}

impl PgRole {
    /// The role as it appears in `application_name`.
    pub fn as_str(&self) -> &'static str {
        match self {
            PgRole::Lock => "lock",
            PgRole::Pool => "pool",
            PgRole::Read => "read",
            PgRole::Auth => "auth",
            PgRole::Side => "side",
            PgRole::Standby => "standby",
            PgRole::Cli => "cli",
            PgRole::Probe => "probe",
        }
    }

    /// Whether a connection in this role belongs to the owner's process and
    /// so runs the fence check when the options carry a fence.
    fn is_fenced(self) -> bool {
        matches!(
            self,
            PgRole::Pool | PgRole::Read | PgRole::Auth | PgRole::Side
        )
    }
}

/// The tag a connection carries when its options name no instance.
const NO_INSTANCE_TAG: &str = "none";

/// `crystalline/<16 hex of owner_key>/<first 8 characters of instance_tag>/<role>`.
///
/// Postgres cuts `application_name` at 63 bytes, and a match on a cut name
/// would silently miss, so only the first 8 characters of the tag (the first
/// group of a UUID) are used. The longest result is 45 bytes. The owner key
/// already mixes in the schema, so the name stays short for any schema.
pub fn application_name(owner_key: i64, instance_tag: &str, role: PgRole) -> String {
    format!(
        "{}{}/{}",
        application_prefix(owner_key),
        short_tag(instance_tag),
        role.as_str()
    )
}

/// `crystalline/<16 hex of owner_key>/`: what every connection to the
/// database of `owner_key` carries at the start of its `application_name`.
pub(crate) fn application_prefix(owner_key: i64) -> String {
    format!("crystalline/{:016x}/", owner_key as u64)
}

/// The part of `instance_tag` that goes into `application_name`: its first 8
/// characters.
pub(crate) fn short_tag(instance_tag: &str) -> String {
    instance_tag.chars().take(8).collect()
}

/// What a connection of the owner's process checks at connect: the lock
/// session `lock_pid` still holds the owner lock `key`. A plain value, never
/// a handle to the owner.
#[derive(Clone, Copy, Debug)]
pub struct OwnerFence {
    /// The owner lock key, [`owner_key`] of the schema.
    pub key: i64,
    /// The backend pid of the session that holds the lock.
    pub lock_pid: i32,
}

/// The per-process settings every connection is built with. The default
/// names no instance and carries no fence, which is how every connection was
/// opened before ownership existed.
#[derive(Clone, Default)]
pub struct PgSessionOptions {
    /// The instance id, of which the first 8 characters go into
    /// `application_name`.
    pub instance_tag: Option<String>,
    /// The fence the owner-process roles check at connect.
    pub fence: Option<OwnerFence>,
}

/// Where a connection goes: the database URL and the schema every
/// connection routes to, if one is configured.
///
/// Its `Debug` shows only the host, port and database of the URL, never the
/// credentials or the query string.
#[derive(Clone)]
pub struct PgTarget {
    /// The `postgres://` URL.
    pub url: String,
    /// The configured schema; `None` uses the database default.
    pub schema: Option<String>,
    /// RDS IAM sign-in (`database.iam_auth`): what the token is signed for
    /// where it differs from the connection. `None` signs in with the URL's
    /// own password, as before.
    pub iam: Option<IamSettings>,
}

/// How a target signs in with RDS IAM: the overrides of what the token is
/// signed for. Plain data, read when a connection is opened; the token, the
/// credentials and the refresh live in the process (`postgres::iam`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IamSettings {
    /// The Region the token is signed for (`database.iam_region`). `None`
    /// reads it from the RDS host name, then from the AWS default chain.
    pub region: Option<String>,
    /// The host the token is signed for (`database.iam_host`). `None` signs
    /// for the host the connection uses.
    pub host: Option<String>,
    /// The port the token is signed for, from `database.iam_host`'s
    /// `:port`. `None` signs for the port the connection uses.
    pub port: Option<u16>,
}

impl std::fmt::Debug for PgTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgTarget")
            .field("url", &super::sanitize_url(&self.url))
            .field("schema", &self.schema)
            .field("iam", &self.iam)
            .finish()
    }
}

/// How the RDS IAM signer of this process stands, for `status`. Never
/// carries the token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IamState {
    /// The host the token is signed for.
    pub host: String,
    /// The port the token is signed for.
    pub port: u16,
    /// The database user the token is signed for.
    pub user: String,
    /// The Region the token is signed for, once known.
    pub region: Option<String>,
    /// Where the Region came from: `setting`, `host name` or `AWS chain`.
    pub region_source: Option<&'static str>,
    /// Until when the current token is good; `None` when there is no good
    /// token.
    pub good_until: Option<std::time::SystemTime>,
    /// The last signing error, cleared by the next good signing.
    pub last_error: Option<String>,
}

/// The RDS IAM signers this process started, one per signing target; empty
/// when it made no IAM connection (or the build has no `rds-iam`).
pub fn iam_states() -> Vec<IamState> {
    #[cfg(feature = "rds-iam")]
    {
        super::iam::states()
    }
    #[cfg(not(feature = "rds-iam"))]
    {
        Vec::new()
    }
}

impl PgTarget {
    /// The target of a Postgres database block. Refuses a block that does not
    /// pass validation, names another backend or has no URL. With
    /// `iam_auth: true` it also refuses a URL that does not fit IAM sign-in
    /// (a password in it, no user, a socket, an `sslmode` that does not
    /// verify the server), and a build without the `rds-iam` feature.
    pub fn from_config(cfg: &DatabaseConfig) -> Result<PgTarget> {
        cfg.validate()
            .map_err(|e| IndexError::Invalid(e.to_string()))?;
        if cfg.backend != DatabaseBackend::Postgres {
            return Err(IndexError::Invalid(
                "the database block does not name the postgres backend".to_string(),
            ));
        }
        let url = cfg.url.clone().ok_or_else(|| {
            IndexError::Invalid("the postgres backend requires a url".to_string())
        })?;
        let iam = if cfg.iam_auth == Some(true) {
            Some(iam_settings(cfg, &url)?)
        } else {
            None
        };
        Ok(PgTarget {
            url,
            schema: cfg.schema.clone(),
            iam,
        })
    }

    /// The `host:port/db` of the URL for people to read, or `None` when the
    /// URL does not parse cleanly enough to show any part of it safely (see
    /// `sanitize_url`).
    pub fn address(&self) -> Option<String> {
        super::sanitize_url(&self.url)
    }

    /// The database for people to read: `host:port/db` and the schema, with
    /// no credentials and no query string, for example
    /// `db.internal:5432/crystalline, schema team_a`. When the address cannot
    /// be shown safely it reads `(address not shown), schema team_a`.
    pub fn describe(&self) -> String {
        let place = self
            .address()
            .unwrap_or_else(|| "(address not shown)".to_string());
        match &self.schema {
            Some(schema) => format!("{place}, schema {schema}"),
            None => format!("{place}, default schema"),
        }
    }
}

impl PgTarget {
    /// The warning a start logs and `doctor` reports when this connection
    /// leaves the machine without `sslmode=verify-full`, `None` when it is
    /// protected, stays on this machine or the URL does not parse (the
    /// connect then says why). Read the way a connect reads it: the URL
    /// first, then the `PG*` environment variables sqlx falls back to.
    /// Names only the host, the port and the mode, never a credential.
    pub fn tls_warning(&self) -> Option<String> {
        let opts = PgConnectOptions::from_str(&self.url).ok()?;
        let query = url::Url::parse(&self.url).ok();
        let param = |keys: &[&str]| {
            query.as_ref().and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| keys.contains(&k.as_ref()))
                    .map(|(_, v)| v.into_owned())
            })
        };
        // `hostaddr` is the address a connect dials when it is set; the host
        // then only names the certificate.
        let dial = param(&["hostaddr"])
            .or_else(|| std::env::var("PGHOSTADDR").ok())
            .unwrap_or_else(|| opts.get_host().to_string());
        let socket = opts.get_socket().is_some() || dial.starts_with('/');
        let defaulted =
            param(&["sslmode", "ssl-mode"]).is_none() && std::env::var_os("PGSSLMODE").is_none();
        let place = if socket {
            dial.clone()
        } else {
            format!("{}:{}", dial, opts.get_port())
        };
        weak_tls_warning(&dial, socket, opts.get_ssl_mode(), defaulted)
            .map(|why| format!("the database connection to {place} {why}"))
    }
}

/// The IAM overrides of `cfg`, after checking that `url` fits IAM sign-in.
#[cfg(feature = "rds-iam")]
fn iam_settings(cfg: &DatabaseConfig, url: &str) -> Result<IamSettings> {
    let opts = PgConnectOptions::from_str(url).map_err(IndexError::from)?;
    super::iam::check_iam_target(url, &opts)?;
    let (host, port) = match cfg.iam_host.as_deref() {
        Some(value) => {
            let (host, port) =
                crystalline_core::config::split_iam_host(value).ok_or_else(|| {
                    IndexError::Invalid(format!(
                        "the database iam_host '{value}' is not a host or host:port"
                    ))
                })?;
            (Some(host.to_string()), port)
        }
        None => (None, None),
    };
    Ok(IamSettings {
        region: cfg
            .iam_region
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_string),
        host,
        port,
    })
}

/// Without the `rds-iam` feature IAM sign-in is not compiled in, so a block
/// that asks for it is refused instead of connecting without a password.
#[cfg(not(feature = "rds-iam"))]
fn iam_settings(_cfg: &DatabaseConfig, _url: &str) -> Result<IamSettings> {
    Err(IndexError::Unsupported(NO_IAM_SUPPORT.to_string()))
}

/// The refusal of IAM sign-in in a build without it.
#[cfg(not(feature = "rds-iam"))]
const NO_IAM_SUPPORT: &str = "this build has no RDS IAM support; rebuild with the rds-iam feature or turn database.iam_auth off";

/// The sentence a failed login gets while IAM sign-in is on.
const IAM_LOGIN_HINT: &str = "With RDS IAM authentication check that the database user has GRANT rds_iam, that the IAM policy's rds-db:connect resource names this database's resource id and this user (case sensitive), and the Region and the signing host (database.iam_region, database.iam_host).";

/// `e` with [`IAM_LOGIN_HINT`] added when `t` signs in with IAM and the
/// server refused the login (SQLSTATE 28000 or 28P01, or RDS's PAM
/// message).
pub(crate) fn with_iam_hint(t: &PgTarget, e: IndexError) -> IndexError {
    if t.iam.is_none() {
        return e;
    }
    match e {
        IndexError::Db {
            message,
            sqlstate,
            source,
        } if matches!(sqlstate.as_deref(), Some("28000" | "28P01"))
            || message.contains("PAM authentication failed") =>
        {
            IndexError::Db {
                message: format!("{message}. {IAM_LOGIN_HINT}"),
                sqlstate,
                source,
            }
        }
        other => other,
    }
}

/// Whether a connection to `dial` (the host name or address a connect dials,
/// or a Unix socket path) stays on this machine: a Unix socket, `localhost`
/// or a loopback address. Everything else leaves it, a private network name
/// included.
pub fn stays_on_this_machine(dial: &str, socket: bool) -> bool {
    if socket || dial.starts_with('/') {
        return true;
    }
    let host = dial.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// The reason a connection to `dial` in `mode` is weaker than
/// `verify-full`, as the second half of a sentence that starts with the
/// connection; `None` when the connection stays on this machine
/// ([`stays_on_this_machine`]) or already verifies the server's certificate
/// and name. `defaulted` says the mode was not set anywhere, so it is sqlx's
/// default, `prefer`. Pure: nothing is read or connected.
pub fn weak_tls_warning(
    dial: &str,
    socket: bool,
    mode: sqlx::postgres::PgSslMode,
    defaulted: bool,
) -> Option<String> {
    use sqlx::postgres::PgSslMode;
    if stays_on_this_machine(dial, socket) {
        return None;
    }
    let (word, what) = match mode {
        PgSslMode::VerifyFull => return None,
        PgSslMode::Disable => (
            "disable",
            "sends everything in plain text, the password included",
        ),
        PgSslMode::Allow | PgSslMode::Prefer => (
            if matches!(mode, PgSslMode::Allow) {
                "allow"
            } else {
                "prefer"
            },
            "does not check the server's certificate and uses plain text when the server offers no TLS",
        ),
        PgSslMode::Require => (
            "require",
            "encrypts but does not check that the certificate was issued for this host, so a machine on the path can pose as the server",
        ),
        PgSslMode::VerifyCa => (
            "verify-ca",
            "checks the certificate's CA but not that it was issued for this host",
        ),
    };
    let set = if defaulted {
        format!("uses sslmode={word}, the default when none is set")
    } else {
        format!("uses sslmode={word}")
    };
    Some(format!(
        "{set}, which {what}. Set sslmode=verify-full in the database URL, plus sslrootcert=<file> when the server's certificate comes from a private CA"
    ))
}

/// The TCP keepalive startup options every connection carries: the first
/// probe after 10 s idle, then every 5 s, and the session is given up after 3
/// unanswered probes.
const KEEPALIVES: [(&str, &str); 3] = [
    ("tcp_keepalives_idle", "10"),
    ("tcp_keepalives_interval", "5"),
    ("tcp_keepalives_count", "3"),
];

/// The connect options of a `role` connection to `t`: the URL's own options,
/// then the `application_name`, the keepalives and, for [`PgRole::Lock`], the
/// idle session and statement timeouts at the current owner timings
/// ([`super::owner::lock_session_settings`]); for [`PgRole::Side`], the side
/// channel's statement timeout ([`super::owner::SIDE_STATEMENT_TIMEOUT`]).
///
/// With IAM sign-in on, the password is the current token of this process's
/// signer for the target ([`super::iam::auth_for`]); the first call waits for
/// the first token.
pub(crate) async fn connect_options(
    t: &PgTarget,
    role: PgRole,
    o: &PgSessionOptions,
) -> Result<PgConnectOptions> {
    let tag = o.instance_tag.as_deref().unwrap_or(NO_INSTANCE_TAG);
    let name = application_name(owner_key(t.schema.as_deref()), tag, role);
    let mut opts = PgConnectOptions::from_str(&t.url)
        .map_err(IndexError::from)?
        .application_name(&name)
        .options(KEEPALIVES);
    match role {
        PgRole::Lock => {
            opts = opts.options(super::owner::lock_session_settings(
                &super::owner::OwnerTimings::current(),
            ));
        }
        PgRole::Side => opts = opts.options([super::owner::side_session_setting()]),
        _ => {}
    }
    #[cfg(feature = "rds-iam")]
    if let Some(iam) = &t.iam {
        let token = super::iam::auth_for(iam, &opts)?.token().await?;
        opts = opts.password(&token);
    }
    #[cfg(not(feature = "rds-iam"))]
    if t.iam.is_some() {
        return Err(IndexError::Unsupported(NO_IAM_SUPPORT.to_string()));
    }
    Ok(opts)
}

/// Whether the session `$2` holds the advisory lock `$1` (a bigint key).
///
/// `pg_locks` shows a bigint key as two unsigned 32-bit halves, `classid`
/// the high one and `objid` the low one, with `objsubid = 1`. `>>` on a
/// bigint is arithmetic, so a key with the high bit set shifts in ones; the
/// mask keeps only the 32 bits the column holds.
pub(crate) const HOLDS_KEY_SQL: &str = "SELECT EXISTS (SELECT 1 FROM pg_locks \
     WHERE locktype = 'advisory' AND pid = $2 AND granted \
     AND classid::bigint = (($1 >> 32) & 4294967295) \
     AND objid::bigint = ($1 & 4294967295) AND objsubid = 1)";

/// How the refusal of a fenced connect begins, so the error mapping can
/// tell it from a real protocol error (see `IndexError`'s `From<sqlx::Error>`).
pub(crate) const FENCED_PREFIX: &str = "this instance no longer owns the database";

/// The error a connect gets when the fence check finds the lock gone.
fn fenced_message(fence: &OwnerFence) -> String {
    format!(
        "{FENCED_PREFIX}: the lock session {} does not hold the owner lock",
        fence.lock_pid
    )
}

/// Ready a fresh session: route it to `schema` and, for an owner-process
/// role with a fence, check that the lock session still holds the lock.
///
/// Shared by [`connect_one`] and the pools' `after_connect`, so a pool's
/// reconnect runs the same check.
pub(crate) async fn prepare_session(
    conn: &mut PgConnection,
    schema: Option<&str>,
    role: PgRole,
    fence: Option<OwnerFence>,
) -> std::result::Result<(), sqlx::Error> {
    if let Some(s) = schema {
        // Only the search path: a schema that does not exist yet is accepted
        // and takes effect once it does.
        let setup = format!("SET search_path TO {}, public", super::quote_ident(s));
        sqlx::raw_sql(AssertSqlSafe(setup))
            .execute(&mut *conn)
            .await?;
    }
    if let Some(fence) = fence.filter(|_| role.is_fenced()) {
        let held: bool = sqlx::query_scalar(HOLDS_KEY_SQL)
            .bind(fence.key)
            .bind(fence.lock_pid)
            .fetch_one(&mut *conn)
            .await?;
        if !held {
            return Err(sqlx::Error::Protocol(fenced_message(&fence)));
        }
    }
    Ok(())
}

/// Open one bare `role` connection to `t`, routed to its schema and, for an
/// owner-process role with a fence, refused when the lock is gone.
pub async fn connect_one(t: &PgTarget, role: PgRole, o: &PgSessionOptions) -> Result<PgConnection> {
    let opts = connect_options(t, role, o).await?;
    let mut conn = PgConnection::connect_with(&opts)
        .await
        .map_err(|e| with_iam_hint(t, IndexError::from(e)))?;
    if let Err(e) = prepare_session(&mut conn, t.schema.as_deref(), role, o.fence).await {
        let _ = conn.close().await;
        return Err(e.into());
    }
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::{PostgresStore, ScratchSchema};

    fn pg_url() -> Option<String> {
        std::env::var("CRYSTALLINE_TEST_POSTGRES_URL")
            .ok()
            .filter(|u| !u.is_empty())
    }

    const ROLES: [PgRole; 8] = [
        PgRole::Lock,
        PgRole::Pool,
        PgRole::Read,
        PgRole::Auth,
        PgRole::Side,
        PgRole::Standby,
        PgRole::Cli,
        PgRole::Probe,
    ];

    /// Only a Unix socket, `localhost` and loopback addresses stay on this
    /// machine; a private network name or address leaves it.
    #[test]
    fn only_sockets_and_loopback_stay_on_this_machine() {
        for (dial, socket) in [
            ("/var/run/postgresql", false),
            ("db", true),
            ("localhost", false),
            ("LocalHost", false),
            ("127.0.0.1", false),
            ("127.8.9.10", false),
            ("::1", false),
            ("[::1]", false),
        ] {
            assert!(stays_on_this_machine(dial, socket), "{dial}");
        }
        for dial in [
            "db.internal",
            "10.0.0.5",
            "192.168.1.2",
            "[2001:db8::1]",
            "localhost.example.com",
        ] {
            assert!(!stays_on_this_machine(dial, false), "{dial}");
        }
    }

    /// Every mode weaker than `verify-full` is named for a host that leaves
    /// the machine, with the fix; `verify-full` and a local connection get
    /// no warning in any mode.
    #[test]
    fn a_remote_connection_weaker_than_verify_full_is_warned_about() {
        use sqlx::postgres::PgSslMode;
        let weak = [
            (PgSslMode::Disable, "sslmode=disable"),
            (PgSslMode::Allow, "sslmode=allow"),
            (PgSslMode::Prefer, "sslmode=prefer"),
            (PgSslMode::Require, "sslmode=require"),
            (PgSslMode::VerifyCa, "sslmode=verify-ca"),
        ];
        for (mode, word) in weak {
            let why = weak_tls_warning("db.internal", false, mode, false)
                .unwrap_or_else(|| panic!("{mode:?} is weaker than verify-full"));
            assert!(why.starts_with(&format!("uses {word},")), "{why}");
            assert!(why.contains("Set sslmode=verify-full"), "{why}");
            assert!(why.contains("sslrootcert"), "{why}");
            assert!(
                weak_tls_warning("localhost", false, mode, false).is_none(),
                "{mode:?} on loopback"
            );
            assert!(
                weak_tls_warning("/tmp", true, mode, false).is_none(),
                "{mode:?} on a socket"
            );
        }
        assert!(weak_tls_warning("db.internal", false, PgSslMode::VerifyFull, false).is_none());
        let defaulted = weak_tls_warning("db.internal", false, PgSslMode::Prefer, true).unwrap();
        assert!(
            defaulted.starts_with("uses sslmode=prefer, the default when none is set,"),
            "{defaulted}"
        );
    }

    /// The warning of a whole URL names the host, the port and the mode, and
    /// never the user, the password or another query value.
    #[test]
    fn the_url_warning_names_the_host_and_never_a_credential() {
        let t = PgTarget {
            url: "postgres://ada:s3cret-pw@db.internal:6543/crystalline?sslmode=require&sslpassword=other-secret".to_string(),
            schema: None,
            iam: None,
        };
        let warning = t
            .tls_warning()
            .expect("require leaves the machine unverified");
        assert!(
            warning
                .starts_with("the database connection to db.internal:6543 uses sslmode=require,"),
            "{warning}"
        );
        for secret in ["ada", "s3cret-pw", "other-secret", "crystalline"] {
            assert!(!warning.contains(secret), "{secret} in {warning}");
        }
        let full = PgTarget {
            url: "postgres://ada:pw@db.internal/c?sslmode=verify-full".to_string(),
            schema: None,
            iam: None,
        };
        assert!(full.tls_warning().is_none());
        let local = PgTarget {
            url: "postgres://ada:pw@127.0.0.1/c?sslmode=disable".to_string(),
            schema: None,
            iam: None,
        };
        assert!(local.tls_warning().is_none());
        let socket = PgTarget {
            url: "postgres://ada:pw@%2Fvar%2Frun%2Fpostgresql/c?sslmode=disable".to_string(),
            schema: None,
            iam: None,
        };
        assert!(socket.tls_warning().is_none());
        // `hostaddr` is what a connect dials: a loopback name in front of a
        // remote address still leaves the machine.
        let dialed = PgTarget {
            url: "postgres://ada:pw@localhost/c?hostaddr=10.0.0.5&sslmode=require".to_string(),
            schema: None,
            iam: None,
        };
        let warning = dialed.tls_warning().expect("the dialed address is remote");
        assert!(warning.contains("10.0.0.5:5432"), "{warning}");
    }

    /// A target is described without its credentials or query string.
    #[test]
    fn describe_never_shows_credentials() {
        let t = PgTarget {
            url: "postgres://ada:secret@db.internal:5432/crystalline?sslmode=require".to_string(),
            schema: Some("team_a".to_string()),
            iam: None,
        };
        assert_eq!(t.describe(), "db.internal:5432/crystalline, schema team_a");
        let t = PgTarget { schema: None, ..t };
        assert_eq!(t.describe(), "db.internal:5432/crystalline, default schema");
        // Credentials in the query string or the fragment: the address is
        // still clean, so it is shown, without them.
        for url in [
            "postgres://db.internal:5432/crystalline?password=secret",
            "postgres://db.internal:5432/crystalline?sslpassword=secret&sslmode=require",
            "postgres://ada:secret@db.internal:5432/crystalline#password=secret",
        ] {
            let t = PgTarget {
                url: url.to_string(),
                schema: None,
                iam: None,
            };
            assert_eq!(
                t.address().as_deref(),
                Some("db.internal:5432/crystalline"),
                "{url}"
            );
        }
        let t = PgTarget {
            url: "postgresql://ada:secret@DB.internal:5432/crystalline".to_string(),
            schema: None,
            iam: None,
        };
        assert_eq!(t.address().as_deref(), Some("DB.internal:5432/crystalline"));
        // Anything in doubt shows no address at all: an `@` in the query with
        // and without credentials before the host, and a password with a raw
        // `?`, `#`, `/` or `@` in it, which is a URL that does not connect and
        // so exactly the one a failed open names.
        for url in [
            "postgres://db.internal:5432/crystalline?user=ada@corp&password=secret",
            "postgres://ada:secret@db.internal:5432/crystalline?user=ada@corp&password=secret",
            "postgres://ada:se@cret@db.internal:5432/crystalline",
            "postgres://ada:pa?ss@db/c",
            "postgres://ada:pa#ss@db/c",
            "postgres://ada:pa/ss@db/c",
            "postgres://ada:12?ss@db/c",
            "postgres://ada:12#ss@db/c",
            "postgres://ada:12/ss@db/c",
            "not a url",
        ] {
            let t = PgTarget {
                url: url.to_string(),
                schema: Some("team_a".to_string()),
                iam: None,
            };
            assert_eq!(t.address(), None, "{url}");
            assert_eq!(t.describe(), "(address not shown), schema team_a", "{url}");
        }
        // For every case above: no piece of a password (three characters or
        // more) and not the user name is ever in the address shown. The two
        // character pieces are left out because `cr` of `secret` is also in
        // `crystalline`; a doubtful URL shows no address at all.
        let cases: [(&str, &str); 13] = [
            (
                "postgres://ada:secret@db.internal:5432/crystalline?sslmode=require",
                "secret",
            ),
            (
                "postgres://db.internal:5432/crystalline?password=secret",
                "secret",
            ),
            (
                "postgres://db.internal:5432/crystalline?sslpassword=secret&sslmode=require",
                "secret",
            ),
            (
                "postgres://ada:secret@db.internal:5432/crystalline#password=secret",
                "secret",
            ),
            (
                "postgres://db.internal:5432/crystalline?user=ada@corp&password=secret",
                "secret",
            ),
            (
                "postgres://ada:secret@db.internal:5432/crystalline?user=ada@corp&password=secret",
                "secret",
            ),
            (
                "postgres://ada:se@cret@db.internal:5432/crystalline",
                "se@cret",
            ),
            ("postgres://ada:pa?ss@db/c", "pa?ss"),
            ("postgres://ada:pa#ss@db/c", "pa#ss"),
            ("postgres://ada:pa/ss@db/c", "pa/ss"),
            ("postgres://ada:12?ss@db/c", "12?ss"),
            ("postgres://ada:12#ss@db/c", "12#ss"),
            ("postgres://ada:12/ss@db/c", "12/ss"),
        ];
        for (url, password) in cases {
            let shown = PgTarget {
                url: url.to_string(),
                schema: None,
                iam: None,
            }
            .address()
            .unwrap_or_default();
            let chars: Vec<char> = password.chars().collect();
            for window in chars.windows(3) {
                let piece: String = window.iter().collect();
                assert!(!shown.contains(&piece), "{url} showed {piece:?}: {shown}");
            }
            assert!(!shown.contains("ada"), "{url}: {shown}");
        }
    }

    /// The longest schema and a full UUID tag still fit in the 63 bytes
    /// Postgres keeps, in every role.
    #[test]
    fn application_name_fits_in_63_bytes() {
        let schema = "s".repeat(63);
        let key = owner_key(Some(&schema));
        let tag = "123e4567-e89b-12d3-a456-426614174000";
        for role in ROLES {
            let name = application_name(key, tag, role);
            assert!(name.len() <= 63, "{name} is {} bytes", name.len());
            assert!(name.starts_with(&format!("crystalline/{:016x}/123e4567/", key as u64)));
            assert!(name.ends_with(role.as_str()));
        }
        assert_eq!(
            application_name(-1, "ab", PgRole::Pool),
            "crystalline/ffffffffffffffff/ab/pool"
        );
    }

    /// The keys are fixed: two instances of different builds on one database
    /// must agree on them, so they never move with a Rust release or a
    /// process. The schema is part of them.
    #[test]
    fn lock_key_is_stable_and_schema_mixed() {
        // The work claim id from before the rename: live claims keep their key.
        assert_eq!(
            lock_key(None, "contradictions:1"),
            8_733_647_130_574_241_276
        );
        assert_eq!(owner_key(Some("team_a")), 1_436_526_938_115_825_605);
        assert_eq!(
            lock_key(Some(""), "contradictions:1"),
            lock_key(None, "contradictions:1")
        );
        assert_ne!(owner_key(Some("a")), owner_key(Some("b")));
        assert_ne!(
            lock_key(Some("a"), "contradictions:1"),
            lock_key(Some("a"), "contradictions:2")
        );
        assert_eq!(owner_key(Some("a")), lock_key(Some("a"), "instance-owner"));
    }

    /// A target is built from a validated Postgres block only.
    #[test]
    fn a_target_comes_from_a_postgres_block() {
        let cfg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://u@h/db".to_string()),
            schema: Some("team_a".to_string()),
            ..Default::default()
        };
        let t = PgTarget::from_config(&cfg).unwrap();
        assert_eq!(t.url, "postgres://u@h/db");
        assert_eq!(t.schema.as_deref(), Some("team_a"));
        assert!(PgTarget::from_config(&DatabaseConfig::default()).is_err());
        let bad = DatabaseConfig {
            schema: Some("Team-A".to_string()),
            ..cfg
        };
        assert!(PgTarget::from_config(&bad).is_err());
    }

    /// A target's `Debug` shows where it goes and never the password or the
    /// query string.
    #[test]
    fn target_debug_hides_the_credentials() {
        let t = PgTarget {
            url: "postgres://alice:s3cret@db.example:5432/crys?password=other".to_string(),
            schema: Some("team_a".to_string()),
            iam: None,
        };
        let shown = format!("{:?}", t.clone());
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(!shown.contains("other"), "{shown}");
        assert!(!shown.contains("alice"), "{shown}");
        assert!(shown.contains("db.example:5432/crys"), "{shown}");
        assert!(shown.contains("team_a"), "{shown}");
    }

    /// The application name and the keepalives go into every role's connect
    /// options, the URL's own options are kept, only the lock connection gets
    /// the idle timeout and only it and the side channel a statement timeout.
    #[tokio::test]
    async fn connect_options_carry_the_name_keepalives_and_lock_timeouts() {
        let t = PgTarget {
            url: "postgres://u@h/db?options=-c%20work_mem%3D4MB".to_string(),
            schema: Some("team_a".to_string()),
            iam: None,
        };
        let o = PgSessionOptions {
            instance_tag: Some("0123456789abcdef".to_string()),
            fence: None,
        };
        let pool = connect_options(&t, PgRole::Pool, &o).await.unwrap();
        assert_eq!(
            pool.get_application_name(),
            Some(application_name(owner_key(Some("team_a")), "01234567", PgRole::Pool).as_str())
        );
        let pool_opts = pool.get_options().unwrap();
        assert!(pool_opts.contains("work_mem"), "{pool_opts}");
        assert!(pool_opts.contains("tcp_keepalives_idle=10"), "{pool_opts}");
        assert!(
            pool_opts.contains("tcp_keepalives_interval=5"),
            "{pool_opts}"
        );
        assert!(pool_opts.contains("tcp_keepalives_count=3"), "{pool_opts}");
        assert!(!pool_opts.contains("statement_timeout"), "{pool_opts}");
        let lock = connect_options(&t, PgRole::Lock, &o).await.unwrap();
        let lock_opts = lock.get_options().unwrap();
        assert!(
            lock_opts.contains("idle_session_timeout=15s"),
            "{lock_opts}"
        );
        assert!(lock_opts.contains("statement_timeout=3s"), "{lock_opts}");
        let side = connect_options(&t, PgRole::Side, &o).await.unwrap();
        let side_opts = side.get_options().unwrap();
        assert!(side_opts.contains("statement_timeout=5s"), "{side_opts}");
        assert!(!side_opts.contains("idle_session_timeout"), "{side_opts}");
        assert!(side_opts.contains("tcp_keepalives_idle=10"), "{side_opts}");
        let untagged = connect_options(&t, PgRole::Cli, &PgSessionOptions::default())
            .await
            .unwrap();
        assert!(
            untagged
                .get_application_name()
                .unwrap()
                .ends_with("/none/cli")
        );
    }

    /// A block with `iam_auth: true` gives a target that signs in with IAM,
    /// with the `iam_host` port split off and an empty Region dropped.
    #[cfg(feature = "rds-iam")]
    #[test]
    fn an_iam_block_gives_an_iam_target() {
        let cfg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://crystalline@localhost:15432/kb?sslmode=verify-ca".to_string()),
            iam_auth: Some(true),
            iam_region: Some(" ".to_string()),
            iam_host: Some("kb.abc.eu-central-1.rds.amazonaws.com:5432".to_string()),
            ..Default::default()
        };
        let t = PgTarget::from_config(&cfg).unwrap();
        assert_eq!(
            t.iam,
            Some(IamSettings {
                region: None,
                host: Some("kb.abc.eu-central-1.rds.amazonaws.com".to_string()),
                port: Some(5432),
            })
        );
        let refused = DatabaseConfig {
            url: Some("postgres://crystalline:pw@localhost/kb?sslmode=verify-full".to_string()),
            ..cfg.clone()
        };
        assert!(PgTarget::from_config(&refused).is_err());
        let off = DatabaseConfig {
            iam_auth: Some(false),
            url: Some("postgres://crystalline:pw@localhost/kb".to_string()),
            ..cfg
        };
        assert_eq!(PgTarget::from_config(&off).unwrap().iam, None);
    }

    /// Every role's connect options carry the signer's token as the
    /// password, and the target's `Debug` does not.
    #[cfg(feature = "rds-iam")]
    #[tokio::test]
    async fn every_role_connects_with_the_iam_token() {
        use sqlx::ConnectOptions;
        crate::postgres::iam::testing::use_fixed_token("iam_roles_user", "rolestoken0042");
        let cfg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://iam_roles_user@db.example:5432/kb".to_string()),
            iam_auth: Some(true),
            ..Default::default()
        };
        let t = PgTarget::from_config(&cfg).unwrap();
        assert!(!format!("{t:?}").contains("rolestoken0042"));
        for role in ROLES {
            let opts = connect_options(&t, role, &PgSessionOptions::default())
                .await
                .unwrap();
            let url = opts.to_url_lossy();
            assert!(
                url.password() == Some("rolestoken0042"),
                "{role:?} has no token"
            );
        }
        assert!(
            iam_states()
                .iter()
                .any(|s| s.user == "iam_roles_user" && s.good_until.is_some())
        );
    }

    /// A store opened on an IAM target registers its write and read pools
    /// with the signer, and the next refresh after the store is dropped
    /// releases them. Runs against a role whose password is the test token.
    #[cfg(feature = "rds-iam")]
    #[tokio::test]
    async fn an_iam_store_registers_its_pools_until_it_is_dropped() {
        let Some(admin_url) = pg_url() else {
            return;
        };
        let role = format!("iam_store_{}", std::process::id());
        let token = format!("iamstoretoken{}", std::process::id());
        let parsed = url::Url::parse(&admin_url).unwrap();
        let database = parsed.path().trim_start_matches('/').to_string();
        let mut admin = PgConnection::connect(&admin_url).await.unwrap();
        for sql in [
            // Grants on the database and DROP OWNED change one catalog row
            // that other tests' roles change too; a shared advisory lock keeps
            // them apart ("tuple concurrently updated").
            "SELECT pg_advisory_lock(7401771)".to_string(),
            format!("DROP ROLE IF EXISTS \"{role}\""),
            format!("CREATE ROLE \"{role}\" LOGIN PASSWORD '{token}'"),
            format!("GRANT CONNECT, CREATE ON DATABASE \"{database}\" TO \"{role}\""),
            format!("GRANT USAGE ON SCHEMA public TO \"{role}\""),
            "SELECT pg_advisory_unlock(7401771)".to_string(),
        ] {
            sqlx::raw_sql(AssertSqlSafe(sql))
                .execute(&mut admin)
                .await
                .unwrap();
        }
        crate::postgres::iam::testing::use_fixed_token(&role, &token);
        let scratch = ScratchSchema::new(&admin_url, "iamst");
        let mut iam_url = parsed.clone();
        iam_url.set_username(&role).unwrap();
        iam_url.set_password(None).unwrap();
        let cfg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some(iam_url.to_string()),
            schema: Some(scratch.name().to_string()),
            iam_auth: Some(true),
            ..Default::default()
        };
        let t = PgTarget::from_config(&cfg).unwrap();
        let store = PostgresStore::build_with(&t, 1, &PgSessionOptions::default())
            .await
            .unwrap();
        let auth = crate::postgres::iam::auth_for(
            t.iam.as_ref().unwrap(),
            &PgConnectOptions::from_str(&t.url).unwrap(),
        )
        .unwrap();
        assert_eq!(auth.pool_count(), 2, "the write and the read pool");
        crate::store::ReadStore::domain_names(&store).await.unwrap();
        let reader =
            crate::store::Store::read_pool(&store).expect("the store has read connections");
        reader.domain_names().await.unwrap();
        drop(reader);
        drop(store);
        auth.refresh_with(&token);
        assert_eq!(
            auth.pool_count(),
            0,
            "the dropped store's pools are released"
        );
        drop(scratch);
        for sql in [
            // Grants on the database and DROP OWNED change one catalog row
            // that other tests' roles change too; a shared advisory lock keeps
            // them apart ("tuple concurrently updated").
            "SELECT pg_advisory_lock(7401771)".to_string(),
            format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{role}'"
            ),
            format!("DROP OWNED BY \"{role}\""),
            format!("DROP ROLE IF EXISTS \"{role}\""),
            "SELECT pg_advisory_unlock(7401771)".to_string(),
        ] {
            let _ = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut admin).await;
        }
        let _ = admin.close().await;
    }

    /// A build without `rds-iam` refuses an IAM block instead of connecting
    /// without a password.
    #[cfg(not(feature = "rds-iam"))]
    #[test]
    fn a_build_without_rds_iam_refuses_an_iam_block() {
        let cfg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://crystalline@db.example/kb?sslmode=verify-full".to_string()),
            iam_auth: Some(true),
            ..Default::default()
        };
        let err = PgTarget::from_config(&cfg).unwrap_err().to_string();
        assert!(err.contains("rebuild with the rds-iam feature"), "{err}");
    }

    /// A refused login gets the IAM sentence only while IAM is on.
    #[test]
    fn a_refused_login_names_the_iam_checks() {
        let refused = || IndexError::Db {
            message: "password authentication failed".to_string(),
            sqlstate: Some("28P01".to_string()),
            source: None,
        };
        let mut t = PgTarget {
            url: "postgres://u@h/db".to_string(),
            schema: None,
            iam: None,
        };
        assert!(!with_iam_hint(&t, refused()).to_string().contains("rds_iam"));
        t.iam = Some(IamSettings::default());
        let with = with_iam_hint(&t, refused()).to_string();
        assert!(with.contains("GRANT rds_iam"), "{with}");
        let other = IndexError::db("connection refused".to_string());
        assert!(!with_iam_hint(&t, other).to_string().contains("rds_iam"));
    }

    /// A key with the high bit set in both halves is found by the sign-safe
    /// split.
    #[tokio::test]
    async fn holds_key_matches_a_negative_key() {
        let Some(url) = pg_url() else {
            eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
            return;
        };
        let scratch = ScratchSchema::new(&url, "hkn");
        let key = (0x8000_0001_8000_0001_u64
            ^ lock_key(Some(scratch.name()), "neg") as u64 & 0x7fff_fffe_7fff_fffe)
            as i64;
        assert!(key < 0);
        let t = PgTarget {
            url: url.clone(),
            schema: None,
            iam: None,
        };
        let mut conn = connect_one(&t, PgRole::Lock, &PgSessionOptions::default())
            .await
            .unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        let before: bool = sqlx::query_scalar(HOLDS_KEY_SQL)
            .bind(key)
            .bind(pid)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert!(!before);
        let taken: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert!(taken);
        let held: bool = sqlx::query_scalar(HOLDS_KEY_SQL)
            .bind(key)
            .bind(pid)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert!(held);
        conn.close().await.unwrap();
    }

    /// The pool and the read connections carry the instance tag in
    /// `application_name`.
    #[tokio::test]
    async fn sessions_carry_application_name() {
        use crate::reader::ReaderBackend;
        use crate::store::ReadStore;
        let Some(url) = pg_url() else {
            eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
            return;
        };
        let scratch = ScratchSchema::new(&url, "san");
        let tag = format!("{:08x}", lock_key(Some(scratch.name()), "tag") as u32);
        let opts = PgSessionOptions {
            instance_tag: Some(tag.clone()),
            fence: None,
        };
        let store = PostgresStore::build_with(
            &PgTarget {
                url: url.clone(),
                schema: Some(scratch.name().to_string()),
                iam: None,
            },
            1,
            &opts,
        )
        .await
        .unwrap();
        store.domain_names().await.unwrap();
        let readers = store.readers.clone().unwrap();
        let lease = readers.lease().await.unwrap();
        lease.store().open_read().await.unwrap();
        let key = owner_key(Some(scratch.name()));
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT application_name FROM pg_stat_activity \
             WHERE starts_with(application_name, $1) ORDER BY 1",
        )
        .bind(format!("crystalline/{:016x}/{tag}/", key as u64))
        .fetch_all(&store.pool)
        .await
        .unwrap();
        lease.store().close_read(true).await;
        for role in [PgRole::Pool, PgRole::Read] {
            let want = application_name(key, &tag, role);
            assert!(names.contains(&want), "{want} not in {names:?}");
        }
    }

    /// A one-connection pool with the store pool's session setup and a
    /// one-second acquire timeout.
    async fn short_pool(t: &PgTarget, o: &PgSessionOptions) -> sqlx::PgPool {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(1));
        crate::postgres::with_session_setup(pool, t.schema.clone(), PgRole::Pool, o.fence, None)
            .connect_lazy_with(connect_options(t, PgRole::Pool, o).await.unwrap())
    }

    /// Take the owner lock of `schema` on a lock connection of its own and
    /// return it with its fence.
    async fn hold_owner_lock(url: &str, schema: &str) -> (PgConnection, OwnerFence) {
        let t = PgTarget {
            url: url.to_string(),
            schema: Some(schema.to_string()),
            iam: None,
        };
        let mut lock = connect_one(&t, PgRole::Lock, &PgSessionOptions::default())
            .await
            .unwrap();
        let key = owner_key(Some(schema));
        let taken: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut lock)
            .await
            .unwrap();
        assert!(taken);
        let lock_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut lock)
            .await
            .unwrap();
        (lock, OwnerFence { key, lock_pid })
    }

    /// A fenced connect fails when the recorded lock session does not hold
    /// the lock: a bare connection, a pool's connections (so a reconnect
    /// cannot bypass it) and a store's whole open. The roles outside the
    /// owner's process do not check.
    #[tokio::test]
    async fn fence_check_refuses_a_connect_when_the_lock_pid_does_not_hold_it() {
        let Some(url) = pg_url() else {
            eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
            return;
        };
        let scratch = ScratchSchema::new(&url, "fcr");
        let (lock, fence) = hold_owner_lock(&url, scratch.name()).await;
        // The lock is held, but by another session than the one recorded.
        let wrong = OwnerFence {
            key: fence.key,
            lock_pid: fence.lock_pid.wrapping_add(1_000_000),
        };
        let t = PgTarget {
            url: url.clone(),
            schema: Some(scratch.name().to_string()),
            iam: None,
        };
        let o = PgSessionOptions {
            instance_tag: Some("fcr".to_string()),
            fence: Some(wrong),
        };
        for role in [PgRole::Pool, PgRole::Read, PgRole::Auth, PgRole::Side] {
            let Err(err) = connect_one(&t, role, &o).await else {
                panic!("a {} connect went ahead", role.as_str());
            };
            assert!(
                err.to_string().starts_with(
                    "database error: this instance no longer owns the database: the lock session"
                ),
                "{err}"
            );
        }
        for role in [PgRole::Lock, PgRole::Standby, PgRole::Cli, PgRole::Probe] {
            connect_one(&t, role, &o)
                .await
                .unwrap()
                .close()
                .await
                .unwrap();
        }
        // A pool's connect retries a failed `after_connect` until its acquire
        // timeout, so a refused pool connection surfaces as a time-out: the
        // store's own pool after its 5 s, a short test pool at once.
        let Err(err) = short_pool(&t, &o).await.acquire().await else {
            panic!("a pool connection went ahead");
        };
        assert!(matches!(err, sqlx::Error::PoolTimedOut), "{err}");
        let refused = PostgresStore::build_with(&t, 0, &o).await;
        let Err(err) = refused else {
            panic!("the store open went ahead");
        };
        assert!(
            err.to_string()
                .contains("could not connect to the database at"),
            "{err}"
        );
        // The right pid, after the lock session is gone.
        drop(lock);
        let gone = PgSessionOptions {
            instance_tag: Some("fcr".to_string()),
            fence: Some(fence),
        };
        let mut refused = false;
        for _ in 0..50 {
            if connect_one(&t, PgRole::Pool, &gone).await.is_err() {
                refused = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(refused, "a connect went ahead after the lock session ended");
    }

    /// A fenced connect goes ahead while the recorded session holds the lock,
    /// for a bare connection and a store's pools, and is refused again once
    /// the lock is released.
    #[tokio::test]
    async fn fence_check_admits_when_held() {
        use crate::store::Store;
        let Some(url) = pg_url() else {
            eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
            return;
        };
        let scratch = ScratchSchema::new(&url, "fca");
        let (mut lock, fence) = hold_owner_lock(&url, scratch.name()).await;
        let t = PgTarget {
            url: url.clone(),
            schema: Some(scratch.name().to_string()),
            iam: None,
        };
        let o = PgSessionOptions {
            instance_tag: Some("fca".to_string()),
            fence: Some(fence),
        };
        connect_one(&t, PgRole::Pool, &o)
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        let store = PostgresStore::build_with(&t, 1, &o).await.unwrap();
        store
            .upsert_domain("one", None, crate::store::DomainKind::Virtual)
            .await
            .unwrap();
        let pool = short_pool(&t, &o).await;
        drop(pool.acquire().await.unwrap());
        // Once the lock is released, a new connection of the same pool is
        // refused.
        let released: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(fence.key)
            .fetch_one(&mut lock)
            .await
            .unwrap();
        assert!(released);
        pool.close().await;
        let Err(err) = short_pool(&t, &o).await.acquire().await else {
            panic!("a pool connection went ahead after the lock was released");
        };
        assert!(matches!(err, sqlx::Error::PoolTimedOut), "{err}");
        lock.close().await.unwrap();
    }

    /// The lock connection carries its timeouts from the first statement.
    #[tokio::test]
    async fn lock_session_has_idle_and_statement_timeouts() {
        let Some(url) = pg_url() else {
            eprintln!("skipped: CRYSTALLINE_TEST_POSTGRES_URL is not set");
            return;
        };
        let t = PgTarget {
            url,
            schema: None,
            iam: None,
        };
        let mut lock = connect_one(&t, PgRole::Lock, &PgSessionOptions::default())
            .await
            .unwrap();
        let idle: String = sqlx::query_scalar("SHOW idle_session_timeout")
            .fetch_one(&mut lock)
            .await
            .unwrap();
        let statement: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut lock)
            .await
            .unwrap();
        assert_eq!((idle.as_str(), statement.as_str()), ("15s", "3s"));
        let keepalive: String = sqlx::query_scalar("SHOW tcp_keepalives_count")
            .fetch_one(&mut lock)
            .await
            .unwrap();
        // A Unix socket has no keepalives and shows 0.
        assert!(keepalive == "3" || keepalive == "0", "{keepalive}");
        lock.close().await.unwrap();
    }
}
