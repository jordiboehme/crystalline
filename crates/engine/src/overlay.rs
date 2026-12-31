//! The environment overlay: a parsed, validated view of the `CRYSTALLINE_*`
//! variables that layer on top of the config file without ever being written
//! back to it.
//!
//! A container deployment configures Crystalline purely through the
//! environment: an immutable image, no `config.yaml` to mount or edit. This
//! module turns the process environment into an [`EnvOverlay`] once at startup
//! and hands back a [`LoadedConfig`] that keeps the two layers apart:
//! `file` is the persisted truth every write goes to, `effective` is
//! `file` with the overlay applied and is what every runtime read uses.
//! Persistence never bakes an env value into the file.
//!
//! Every setting variable reuses its [`crate::settings`] registry spec for
//! validation, so an env value is checked exactly the way `config set` checks
//! the same key. A bad value of a known variable is fatal and names the
//! offending variable; an unrecognized `CRYSTALLINE_*` name only warns, so a
//! newer image reading an older binary's environment degrades gracefully
//! rather than refusing to start.
//!
//! One variable is deliberately not fatal: `CRYSTALLINE_SERVICE_PUBLIC_URL` is
//! dropped with a warning naming the key, the value and the reason, and the
//! address people open the web UI at is derived per caller as an unset key
//! already is. An address a browser opens is not worth refusing to start a
//! daemon over, and the container image binds `0.0.0.0`, which this key
//! refuses, so an operator who copied that bind across would otherwise have an
//! instance that never comes up. The same drop runs over the file layer in
//! [`EnvOverlay::apply`], for a value hand-edited past every validator.
//!
//! Precedence, highest to lowest: command-line flags, then this overlay, then
//! the config file, then the built-in defaults.
//!
//! The overlay also carries env-defined domains: `CRYSTALLINE_DOMAIN_<NAME>`
//! registers a file domain rooted at a path, and an optional
//! `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN=owner/repo[/subpath][@branch]` attaches a
//! GitHub origin to it so a headless node bootstraps the team domain itself on
//! first contact. `CRYSTALLINE_DOMAIN_<NAME>_REVIEW=overlay` puts that domain
//! in review mode, so every write on the node joins its author's own draft and
//! the folder goes on saying what the team reviewed.
//! `CRYSTALLINE_DOMAIN_<NAME>_READERS=shared|private` says who may read a team
//! domain on an instance with a GitHub App (absent reads as private, with one
//! startup warning naming the variable). These domains are merged
//! into the effective config last (env wins over a file entry of the same name)
//! and are never written back to the file. Four grammar consequences follow
//! from the three suffix rules and are load-bearing: a domain whose env fragment
//! would end in `_ORIGIN` cannot be env-defined (that spelling is always read
//! as an origin attachment), a domain whose env fragment would end in `_REVIEW`
//! cannot be env-defined either (so there is no env-defined domain named
//! `code-review`, because `CRYSTALLINE_DOMAIN_CODE_REVIEW` is review mode for a
//! domain named `code`), nor one whose fragment would end in `_READERS` (no
//! env-defined domain named `team-readers`), and a file domain whose name
//! contains an underscore cannot be env-shadowed (env names map `_` to `-`, so
//! they never collide with an underscore name).
//!
//! `CRYSTALLINE_GITHUB_TOKEN` carries a GitHub token for a headless node: see
//! [`GITHUB_TOKEN_ENV`] and [`EnvOverlay::github_token`]. It is never applied
//! to a `GlobalConfig` (there is no config field for it), never appears in
//! [`EnvOverlay::active_overrides`] beyond a `(set)` placeholder and never
//! prints through this type's `Debug` impl, which redacts it by hand.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crystalline_core::config::{
    self, DomainEntry, GlobalConfig, NameOrigin, OriginConfig, ReviewMode,
};

use crystalline_remote::github::app_store::AppCredentials;

use crate::origin;
use crate::settings;

/// The variable naming an alternate config file path. Lower priority than a
/// `--config` flag, higher than the default global path. A leading `~` is
/// expanded like every other path Crystalline reads.
pub const CONFIG_PATH_ENV: &str = "CRYSTALLINE_CONFIG";

/// The prefix for an env-defined domain, `CRYSTALLINE_DOMAIN_<NAME>`. A
/// variable with this prefix defines a file domain (or, with the `_ORIGIN`
/// suffix, attaches an origin to one); see [`EnvOverlay::from_vars`] for the
/// full grammar.
pub const DOMAIN_ENV_PREFIX: &str = "CRYSTALLINE_DOMAIN_";

/// The suffix on the variable that attaches an origin to an env-defined
/// domain: `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN`.
const DOMAIN_ORIGIN_SUFFIX: &str = "_ORIGIN";

/// The suffix on the variable that puts an env-defined domain in review mode:
/// `CRYSTALLINE_DOMAIN_<NAME>_REVIEW`. Read exactly the way
/// [`DOMAIN_ORIGIN_SUFFIX`] is, and it narrows the grammar the same way: a
/// domain whose fragment would end in `_REVIEW` cannot be env-defined.
const DOMAIN_REVIEW_SUFFIX: &str = "_REVIEW";

/// The suffix on the variable that says who may read an env-defined team
/// domain on an instance with a GitHub App:
/// `CRYSTALLINE_DOMAIN_<NAME>_READERS=shared|private`. Read exactly the way
/// [`DOMAIN_ORIGIN_SUFFIX`] is, and it narrows the grammar the same way: a
/// domain whose fragment would end in `_READERS` cannot be env-defined.
const DOMAIN_READERS_SUFFIX: &str = "_READERS";

/// The one value [`DOMAIN_REVIEW_SUFFIX`] takes, the env spelling of
/// [`crystalline_core::config::ReviewMode::Overlay`].
const REVIEW_OVERLAY_VALUE: &str = "overlay";

/// The variable carrying a GitHub token for a headless node:
/// `CRYSTALLINE_GITHUB_TOKEN`. Checked before the keyring and the file store
/// (see `Engine::github_credential`), so a container with this variable set
/// never needs an interactive sign-in. Read-only: a saved token is never
/// consulted while this is set, `connect github` refuses and `crates/remote`
/// never reads it itself (see `crate::engine::Engine::github_credential`
/// and the `crystalline_remote::token` module docs).
pub const GITHUB_TOKEN_ENV: &str = "CRYSTALLINE_GITHUB_TOKEN";

/// The variables that carry a GitHub App's credentials for a headless node.
/// Any one set requires [`GITHUB_APP_ID_ENV`], [`GITHUB_APP_CLIENT_ID_ENV`]
/// and [`GITHUB_APP_PRIVATE_KEY_ENV`] together; the private key and the two
/// secrets also take a `_FILE` form. They are not settings-registry keys and
/// never reach `config.yaml` (docs name them `github.app.*`); like
/// [`GITHUB_TOKEN_ENV`] they are read-only and win over a saved App.
pub const GITHUB_APP_ID_ENV: &str = "CRYSTALLINE_GITHUB_APP_ID";
/// See [`GITHUB_APP_ID_ENV`].
pub const GITHUB_APP_CLIENT_ID_ENV: &str = "CRYSTALLINE_GITHUB_APP_CLIENT_ID";
/// See [`GITHUB_APP_ID_ENV`].
pub const GITHUB_APP_CLIENT_SECRET_ENV: &str = "CRYSTALLINE_GITHUB_APP_CLIENT_SECRET";
/// See [`GITHUB_APP_ID_ENV`].
pub const GITHUB_APP_PRIVATE_KEY_ENV: &str = "CRYSTALLINE_GITHUB_APP_PRIVATE_KEY";
/// See [`GITHUB_APP_ID_ENV`].
pub const GITHUB_APP_WEBHOOK_SECRET_ENV: &str = "CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET";

/// The variables that set the `embeddings` block, each with the key it sets.
/// Like the `database` block they are not settings-registry keys: the block
/// is read at start, never stored by `config set`, `configure` or Fluid,
/// because a new model means embedding everything again. Each variable wins
/// over the same key of the block the configuration carries; see
/// [`EnvOverlay::embeddings_over`].
pub const EMBEDDINGS_ENVS: [(&str, &str); 7] = [
    ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "provider"),
    ("CRYSTALLINE_EMBEDDINGS_MODEL", "model"),
    ("CRYSTALLINE_EMBEDDINGS_ENDPOINT", "endpoint"),
    ("CRYSTALLINE_EMBEDDINGS_API_KEY_ENV", "api_key_env"),
    ("CRYSTALLINE_EMBEDDINGS_REGION", "region"),
    ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "dimensions"),
    (
        "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
        "background_requests_per_minute",
    ),
];

/// The `CRYSTALLINE_EMBEDDINGS_*` values that were set and not empty, the
/// two numbers already read as numbers. Nothing here is secret:
/// `api_key_env` names a variable, not a key.
#[derive(Debug, Clone, Default)]
struct EnvEmbeddings {
    provider: Option<String>,
    model: Option<String>,
    endpoint: Option<String>,
    api_key_env: Option<String>,
    region: Option<String>,
    dimensions: Option<usize>,
    background_requests_per_minute: Option<u32>,
    /// Every variable that was set, as (variable, key, value), in
    /// [`EMBEDDINGS_ENVS`] order.
    set: Vec<(&'static str, &'static str, String)>,
}

impl EnvEmbeddings {
    /// Read the variables found in the environment. A number variable that is
    /// not a number stops the parse, naming the variable.
    fn from_vars(vars: &HashMap<&'static str, String>) -> Result<EnvEmbeddings, OverlayError> {
        let mut out = EnvEmbeddings::default();
        for (var, key) in EMBEDDINGS_ENVS {
            let Some(value) = vars.get(var) else {
                continue;
            };
            let text = Some(value.clone());
            match key {
                "provider" => out.provider = text,
                "model" => out.model = text,
                "endpoint" => out.endpoint = text,
                "api_key_env" => out.api_key_env = text,
                "region" => out.region = text,
                "dimensions" => {
                    out.dimensions = Some(value.parse::<usize>().map_err(|_| {
                        OverlayError(format!(
                            "invalid environment variable {var}: must be a whole number, got {value}"
                        ))
                    })?);
                }
                _ => {
                    out.background_requests_per_minute = Some(
                        value
                            .parse::<u32>()
                            .ok()
                            .filter(|n| *n > 0)
                            .ok_or_else(|| {
                                OverlayError(format!(
                                    "invalid environment variable {var}: must be a positive whole number, got {value}"
                                ))
                            })?,
                    );
                }
            }
            out.set.push((var, key, value.clone()));
        }
        Ok(out)
    }

    /// The variables that were set, for a message: "variable X" or
    /// "variables X, Y and Z".
    fn named(&self) -> String {
        let vars: Vec<&str> = self.set.iter().map(|(var, _, _)| *var).collect();
        match vars.as_slice() {
            [one] => format!("variable {one}"),
            [rest @ .., last] => format!("variables {} and {last}", rest.join(", ")),
            [] => "variables".to_string(),
        }
    }
}

/// The install-channel marker env var. The mcpb manifest sets it to "mcpb".
pub use crystalline_core::desktop_extension::CHANNEL_ENV;

/// The launcher version env var. The standard Claude Desktop extension's
/// launcher sets it to its own version, so the bridge can tell the agent when
/// that extension is older than this binary supports.
pub const LAUNCHER_VERSION_ENV: &str = "CRYSTALLINE_LAUNCHER_VERSION";

/// The test-only variable that parks a blocking task in a daemon; see
/// `parked_blocking_task`.
pub const PARK_BLOCKING_ENV: &str = "CRYSTALLINE_TEST_PARK_BLOCKING_SECS";

/// The test-only variable that holds the daemon's contradiction model load on
/// a blocking thread instead of loading; see `held_nli_load` in the engine.
pub const NLI_LOAD_HOLD_ENV: &str = "CRYSTALLINE_TEST_NLI_LOAD_HOLD_SECS";

/// The test-only variable naming the test process that started a daemon; a
/// debug build's daemon stops once that process is gone. See
/// `test_parent_gone` in the service crate's daemon.
pub const TEST_PARENT_PID_ENV: &str = "CRYSTALLINE_TEST_PARENT_PID";

/// The test-only variable that sets how often a daemon looks at its config
/// file, in milliseconds; `0` turns the look off. See `config_look_every` in
/// the service crate's daemon.
pub const TEST_CONFIG_LOOK_ENV: &str = "CRYSTALLINE_TEST_CONFIG_LOOK_MS";

/// Variables that live outside the settings registry and are read elsewhere.
/// They are skipped silently rather than warned about, so a legitimate
/// deployment does not get a spurious warning for a variable Crystalline
/// itself documents. [`GITHUB_TOKEN_ENV`] is handled separately in
/// [`EnvOverlay::from_vars`], not through this list, since it becomes real
/// overlay state rather than being ignored.
///
/// Public so the service crate's shaping set can check every entry is
/// classified.
pub const RESERVED_VARS: &[&str] = &[
    "CRYSTALLINE_MODELS_DIR",
    // `crystalline_index::device`: `off` keeps the embedding model and the
    // NLI model on the CPU on an Apple Silicon Mac. Read when a model loads,
    // never through the settings registry.
    crystalline_index::ACCELERATION_ENV,
    "CRYSTALLINE_HEARTBEAT_SECS",
    "CRYSTALLINE_STALE_SECS",
    // The Claude Desktop extension's manifest sets it for its launcher, which
    // drops it before it starts `crystalline mcp`. Reserved so a hand run
    // with it set logs no warning.
    crystalline_core::desktop_extension::BINARY_ENV,
    "CRYSTALLINE_TEST_POSTGRES_URL",
    // The owner-lock tests scale the takeover timings down so a handover
    // takes milliseconds. Read straight from the environment, never through
    // the settings registry.
    "CRYSTALLINE_TEST_OWNER_TIMING_SCALE",
    // The Postgres start's test hold (`START_HOLD_ENV` in the service
    // crate's standby): a debug daemon waits this many milliseconds right
    // after it took the owner lock. Read straight from the environment.
    "CRYSTALLINE_TEST_START_HOLD_MS",
    // The fenced exit's test hold (`FENCE_EXIT_HOLD_ENV` in the service
    // crate's standby): a debug daemon that lost the owner lock waits this
    // many milliseconds before it exits. Read straight from the environment.
    "CRYSTALLINE_TEST_FENCE_EXIT_HOLD_MS",
    // The CLI's token-store seam (`crystalline::cmd::test_token_store_dir`):
    // it points a `connect github` at a plain file under a tempdir so the
    // tests never reach this machine's keychain. Read straight from the
    // environment in the CLI, never through the settings registry, so reserve
    // it here or every run that uses it logs a spurious warning - the same
    // reason the postgres line above it is here.
    "CRYSTALLINE_TEST_TOKEN_STORE_DIR",
    // The two debug-build seams of the packaged bridge
    // (`crystalline_service::runs_in::TEST_PACKAGE_ENV` and
    // `crystalline_service::daemon_task::TEST_DAEMON_TASK_ENV`), read straight
    // from the environment by the service crate, so reserved here or every
    // test run that sets them logs a warning.
    "CRYSTALLINE_TEST_PACKAGE",
    "CRYSTALLINE_TEST_DAEMON_TASK",
    // The debug-build open seam (`desktop_open::TEST_DESKTOP_OPEN_ENV` in
    // the service crate): `install claude-desktop` and the extension update
    // record or refuse the open instead of opening Claude Desktop. Read straight from the
    // environment, so reserved for the same reason.
    "CRYSTALLINE_TEST_DESKTOP_OPEN",
    // The updater's debug-build seams (`crystalline_service::update::client`,
    // `crystalline_core::update::trusted_keys` and the CLI's session-start
    // block): the release API root, the download root, an extra trusted key
    // and the install method a test binary acts as. Read straight from the
    // environment, and only by a debug build, so reserved here or every test
    // run that sets them logs a warning. Gated like the seams themselves:
    // a release binary must not carry their names at all, and the release
    // workflow's `check-signature` job greps for them.
    #[cfg(debug_assertions)]
    "CRYSTALLINE_TEST_UPDATE_API",
    #[cfg(debug_assertions)]
    "CRYSTALLINE_TEST_UPDATE_DOWNLOAD",
    #[cfg(debug_assertions)]
    "CRYSTALLINE_TEST_UPDATE_KEY",
    #[cfg(debug_assertions)]
    "CRYSTALLINE_TEST_UPDATE_METHOD",
    // The number a debug-build daemon records when it sends metrics
    // (`record_test_sample` in the service crate's daemon). Reserved and
    // gated for the same reasons as the updater's seams.
    #[cfg(debug_assertions)]
    "CRYSTALLINE_TEST_METRICS_SAMPLE",
    // `crystalline_remote::token`'s boolean kill switch
    // (`refuse_real_keychain`): set, it refuses the real OS keychain
    // backend everywhere in that module and falls back to the file store at
    // whatever directory the caller already resolved, rather than
    // redirecting to a directory of its own the way the variable above
    // does. Read straight from the environment in `crates/remote`, never
    // through the settings registry, so reserved here for the same reason.
    "CRYSTALLINE_TEST_NO_KEYCHAIN",
    // The daemon's parked blocking task (`crate::daemon::parked_blocking_task`),
    // which the shutdown test uses to hold a `spawn_blocking` open while the
    // daemon is asked to stop. Read straight from the environment in
    // `run_serve`, so reserved for the same reason as the two above.
    PARK_BLOCKING_ENV,
    // The engine's held contradiction model load (`held_nli_load`), which
    // the same shutdown test family uses to keep a load on a blocking thread
    // while the daemon is asked to stop. Read straight from the environment.
    NLI_LOAD_HOLD_ENV,
    // The test process a daemon belongs to (`test_parent_gone` in the
    // service crate's daemon): every test child carries it, so it is
    // reserved like the two above. Only a debug build reads it.
    TEST_PARENT_PID_ENV,
    // The pace of the daemon's look at its config file (`config_look_every`
    // in the service crate's daemon). Only a debug build reads it.
    TEST_CONFIG_LOOK_ENV,
    // The install-channel marker (see [`CHANNEL_ENV`]): the mcpb
    // manifest sets it so the degraded status server can tell the Desktop
    // extension apart from a plain install. It is read straight from the
    // environment in `crate::stub`, never through the settings registry, so
    // reserve it here or every mcpb session logs a spurious warning.
    CHANNEL_ENV,
    // The launcher's version (see [`LAUNCHER_VERSION_ENV`]): the standard
    // Claude Desktop extension's launcher sets it beside the channel marker,
    // and the bridge in the service crate reads it straight from its own
    // environment, so reserved here for the same reason.
    LAUNCHER_VERSION_ENV,
    // A connected server from the environment (`crystalline_remote::env_source`):
    // its URL, a personal MCP token for it and the list of domains it takes. Read straight from the
    // environment, never through the settings registry, and sharing the
    // `CRYSTALLINE_REMOTE_` prefix with `remote.deadline_ms`'s own variable,
    // so reserved here or every container that sets them logs a warning.
    "CRYSTALLINE_REMOTE_URL",
    "CRYSTALLINE_REMOTE_TOKEN",
    "CRYSTALLINE_REMOTE_DOMAINS",
    // The first admin from the environment (`first_admin` in the service
    // crate): a name and a password, each plain or as a `_FILE` path for a
    // Docker secret. Read straight from the environment, never through the
    // settings registry, so reserved here or every container that sets them
    // logs an unknown-setting warning.
    "CRYSTALLINE_ADMIN_NAME",
    "CRYSTALLINE_ADMIN_NAME_FILE",
    "CRYSTALLINE_ADMIN_PASSWORD",
    "CRYSTALLINE_ADMIN_PASSWORD_FILE",
    // The operator's own first-run setup token (`setup_token` in the service
    // crate's daemon), plain or as a `_FILE` path. Read by `serve` only,
    // because its length floor is a serve rule, so reserved here.
    "CRYSTALLINE_SETUP_TOKEN",
    "CRYSTALLINE_SETUP_TOKEN_FILE",
    // The key that seals the secrets kept in Postgres
    // (`crystalline_remote::sealed::SealKey::from_env`), plain or as a `_FILE`
    // path for a Docker secret. Read straight from the environment, never
    // through the settings registry, so reserved here.
    "CRYSTALLINE_SECRET_KEY",
    "CRYSTALLINE_SECRET_KEY_FILE",
    // Read straight from the environment when a store opens
    // (`crystalline_index::reader`): `0` turns the read connections off.
    crystalline_index::reader::READ_CONNECTIONS_ENV,
    // Read in `main` and when logging starts, before the config overlay
    // loads (`crystalline_service::logging`): the log format, the embedding
    // thread count and the marker `main` leaves beside `RAYON_NUM_THREADS`
    // for a daemon it starts.
    "CRYSTALLINE_LOG_FORMAT",
    "CRYSTALLINE_EMBED_THREADS",
    "CRYSTALLINE_EMBED_THREADS_FROM",
    // Read straight from the environment when the daemon starts
    // (`crystalline_service::metrics`): whether metrics are sent and what
    // they may hold.
    "CRYSTALLINE_METRICS",
    "CRYSTALLINE_METRICS_DOMAINS",
    "CRYSTALLINE_METRICS_USAGE",
];

/// An error parsing the environment overlay. The message names the offending
/// variable and is safe to show an operator as-is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct OverlayError(String);

/// One env-defined domain: the variable that defined it and the resulting
/// [`DomainEntry`]. The `var` is kept so a guard message (a refused
/// `domain remove`, an `origin_add` name clash) can name the exact variable an
/// operator has to unset to manage the domain in the config file instead.
#[derive(Debug, Clone)]
pub struct EnvDomain {
    /// The variable that defined the domain, `CRYSTALLINE_DOMAIN_<NAME>`.
    pub var: String,
    /// The file-kind domain entry, carrying its root path and, when a matching
    /// `_ORIGIN` variable was present, its GitHub origin.
    pub entry: DomainEntry,
    /// Who may read it on an instance with a GitHub App, from a matching
    /// `_READERS` variable; `None` when the variable is absent, which reads
    /// as private (see [`EnvDomain::readers_var`]).
    pub readers: Option<crate::params::Readers>,
}

impl EnvDomain {
    /// The variable that says who may read this domain,
    /// `CRYSTALLINE_DOMAIN_<NAME>_READERS`, for the startup warning that
    /// names it when it is absent.
    pub fn readers_var(&self) -> String {
        format!("{}{DOMAIN_READERS_SUFFIX}", self.var)
    }
}

/// The validated environment overlay: the `CRYSTALLINE_*` variables that layer
/// on top of the config file. Parsed once, then applied to a file config to
/// produce the effective config every runtime read uses.
///
/// Deliberately does not derive `Debug`: [`EnvOverlay::github_token`] carries
/// a secret, so the impl below is written by hand to redact it, the same way
/// `crystalline_remote::StoredToken` redacts `access_token`.
#[derive(Clone, Default)]
pub struct EnvOverlay {
    /// Registry key to raw value, one entry per setting variable that was
    /// present and non-empty. Each value was validated at parse time by
    /// running its registry spec's `apply`, so replaying it later cannot fail.
    settings: Vec<(String, String)>,
    /// Env-defined domains keyed by domain name (the mapped, lowercased,
    /// hyphenated form). Merged into the effective domain map last, so an env
    /// domain wins over a file entry of the same name.
    domains: IndexMap<String, EnvDomain>,
    /// The GitHub token from [`GITHUB_TOKEN_ENV`], when set and non-empty.
    /// Never written back to the config file and never the `Default`/`Clone`
    /// derive's business to print: see the manual `Debug` impl below.
    github_token: Option<String>,
    /// The GitHub App from the `CRYSTALLINE_GITHUB_APP_*` variables
    /// ([`GITHUB_APP_ID_ENV`]): `None` when none is set, `Err` with a
    /// sentence (never carrying a secret) when the values do not make a
    /// usable App. Its `host` is left empty here: the overlay cannot see a
    /// `github.api_url` that only the config file carries, so
    /// [`EnvOverlay::github_app`] fills it from the caller's effective value.
    github_app: Option<Result<AppCredentials, String>>,
    /// The `CRYSTALLINE_GITHUB_APP_*` variable actually set for each field, as
    /// (key, variable), for [`EnvOverlay::active_overrides`].
    github_app_vars: Vec<(&'static str, String)>,
    /// The config file path from [`CONFIG_PATH_ENV`], tilde-expanded. `None`
    /// when the variable is absent or empty.
    config_path: Option<PathBuf>,
    /// The `CRYSTALLINE_EMBEDDINGS_*` values ([`EMBEDDINGS_ENVS`]).
    embeddings: EnvEmbeddings,
    /// The secrets that came from a `_FILE` variable, as (plain variable,
    /// file variable). [`EnvOverlay::active_overrides`] names the file
    /// variable for these, because that is the one set in the environment.
    file_sourced: Vec<(String, String)>,
}

/// The settings pairs with every credential value replaced, for `Debug`. An
/// overlay reaches a log line or a panic message as a whole struct, and a
/// secret must not ride along when it does. Which keys are credentials is
/// the registry's call ([`settings::is_secret_key`]), so this list never
/// drifts from what `config show` masks.
fn redacted_settings(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(key, value)| {
            let shown = if settings::is_secret_key(key) {
                settings::SECRET_DISPLAY
            } else {
                value.as_str()
            };
            (key.as_str(), shown)
        })
        .collect()
}

/// Redacts `github_token` and every secret setting: an `EnvOverlay` is
/// long-lived on `Engine` and far more likely to reach a log line or a test
/// failure message through `Debug` than through any deliberate print, so the
/// secrets are masked unconditionally rather than trusting every future caller
/// to remember not to print them.
impl std::fmt::Debug for EnvOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvOverlay")
            .field("settings", &redacted_settings(&self.settings))
            .field("domains", &self.domains)
            .field(
                "github_token",
                &self.github_token.as_ref().map(|_| "<redacted>"),
            )
            .field("github_app", &self.github_app)
            .field("config_path", &self.config_path)
            .field("embeddings", &self.embeddings)
            .field("file_sourced", &self.file_sourced)
            .finish()
    }
}

impl EnvOverlay {
    /// Parse an overlay from an iterator of `(name, value)` pairs. This is the
    /// testable seam: it never touches the process environment, so a test can
    /// inject an exact set of variables without racing every other test in the
    /// same process.
    ///
    /// Each setting variable is validated by running its registry spec's
    /// `apply` against a scratch config; a bad value aborts with an
    /// [`OverlayError`] naming the variable. After every setting is applied,
    /// the combined `database` backend-and-url check runs once, the eager
    /// version of the store-factory check `config set` defers. An empty value
    /// is treated as unset (mirroring the `CRYSTALLINE_MODELS_DIR` precedent in
    /// core). An unrecognized `CRYSTALLINE_*` name only warns.
    ///
    /// Env-defined domains are parsed too. `CRYSTALLINE_DOMAIN_<NAME>=<path>`
    /// registers a file domain: `<NAME>` must be non-empty and match
    /// `[A-Za-z0-9_]+`, and the domain name is `<NAME>` lowercased with `_`
    /// mapped to `-` (so `TEAM_KNOWLEDGE` becomes `team-knowledge`); an empty
    /// or whitespace-only path is fatal, and the path is tilde-expanded.
    /// `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN=owner/repo[/subpath][@branch]`
    /// attaches a GitHub origin to the `<NAME>` domain: every variable ending
    /// in `_ORIGIN` is read as an origin attachment, and one whose base
    /// `CRYSTALLINE_DOMAIN_<NAME>` is not itself defined is fatal.
    /// `CRYSTALLINE_DOMAIN_<NAME>_REVIEW=overlay` puts the `<NAME>` domain in
    /// review mode and is read the same way, with the same orphan rule; any
    /// other value is fatal naming the variable, since a value nobody
    /// recognizes read as "off" would be a node quietly not reviewing anything.
    /// All `CRYSTALLINE_DOMAIN_*` variables are collected first, so an origin
    /// or a review attachment may appear before its base domain in the iterator
    /// without failing.
    ///
    /// [`GITHUB_TOKEN_ENV`], when present and non-empty, is captured as
    /// [`EnvOverlay::github_token`]; an empty value reads as unset, the same
    /// as every setting variable.
    ///
    /// Each of the three file-backed secrets may also come from a file named
    /// by its `_FILE` form; see [`EnvOverlay::from_vars_reading`].
    pub fn from_vars<I>(vars: I) -> Result<EnvOverlay, OverlayError>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        EnvOverlay::from_vars_reading(vars, |path| std::fs::read_to_string(path))
    }

    /// [`EnvOverlay::from_vars`] with the file reader injected, the seam the
    /// `_FILE` tests use. The three file-backed secrets
    /// ([`crystalline_core::secret_env::FILE_BACKED`]) are resolved first:
    /// a file form becomes the plain variable carrying the file's content,
    /// both forms set or an unreadable file fails the load naming the
    /// variable, and every later step sees only plain variables.
    pub fn from_vars_reading<I>(
        vars: I,
        read: impl Fn(&Path) -> std::io::Result<String>,
    ) -> Result<EnvOverlay, OverlayError>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let (vars, file_sourced) = resolve_file_secrets(vars.into_iter().collect(), &read)?;
        let mut settings = Vec::new();
        let mut config_path = None;
        let mut github_token = None;
        let mut app_vars: HashMap<&'static str, String> = HashMap::new();
        let mut embeddings_vars: HashMap<&'static str, String> = HashMap::new();
        // A scratch config the setting values are applied to as they parse, so
        // the combined database check below sees every applied value at once.
        let mut scratch = GlobalConfig::default();
        // Env-domain variables are collected across the whole iterator and
        // resolved afterwards, so an `_ORIGIN` attachment finds its base domain
        // regardless of the order the two variables arrive in.
        let mut domain_vars: Vec<(String, String)> = Vec::new();
        let mut origin_vars: Vec<(String, String)> = Vec::new();
        let mut review_vars: Vec<(String, String)> = Vec::new();
        let mut readers_vars: Vec<(String, String)> = Vec::new();

        for (name, value) in vars {
            // A plain, non-Crystalline variable is not ours to reason about.
            if !name.starts_with("CRYSTALLINE_") {
                continue;
            }
            if name == CONFIG_PATH_ENV {
                if !value.is_empty() {
                    config_path = Some(config::expand_tilde(&value));
                }
                continue;
            }
            if name == GITHUB_TOKEN_ENV {
                if !value.is_empty() {
                    github_token = Some(value);
                }
                continue;
            }
            if let Some(field) = GITHUB_APP_ENVS.iter().find(|(var, _)| *var == name) {
                if !value.is_empty() {
                    app_vars.insert(field.0, value);
                }
                continue;
            }
            if let Some((var, _)) = EMBEDDINGS_ENVS.iter().find(|(var, _)| *var == name) {
                if !value.is_empty() {
                    embeddings_vars.insert(var, value);
                }
                continue;
            }
            if let Some(spec) = settings::registry().iter().find(|s| s.env_var() == name) {
                // An empty value reads as unset, so `VAR=` in a compose file
                // does not force a setting to the empty string.
                if value.is_empty() {
                    continue;
                }
                // The one key whose bad value is dropped rather than refused.
                // An address people open in a browser is not worth refusing to
                // start over, and the container image binds `0.0.0.0`, so an
                // operator who copied that bind into this variable would have
                // a daemon that never comes up. Said once, here, where the
                // value arrived; an unset key derives one per caller.
                if spec.key == settings::PUBLIC_URL_KEY
                    && let Some(warning) = settings::unusable_public_url_warning(&value)
                {
                    tracing::warn!("{warning}");
                    continue;
                }
                settings::apply(&mut scratch, spec.key, &value).map_err(|e| {
                    OverlayError(format!("invalid environment variable {name}: {e}"))
                })?;
                settings.push((spec.key.to_string(), value));
                continue;
            }
            if let Some(fragment) = name.strip_prefix(DOMAIN_ENV_PREFIX) {
                // Every `_ORIGIN`-suffixed name is an origin attachment, every
                // `_REVIEW`-suffixed one a review-mode attachment and every
                // `_READERS`-suffixed one a readers attachment; every other
                // is a domain definition. All four are resolved
                // below. An empty attachment value reads as "no attachment",
                // matching the empty-is-unset convention of every other
                // variable (an empty domain PATH stays an error: the base
                // variable declares a domain, so it has to say where the domain
                // lives).
                if fragment.ends_with(DOMAIN_ORIGIN_SUFFIX) {
                    if !value.is_empty() {
                        origin_vars.push((name, value));
                    }
                } else if fragment.ends_with(DOMAIN_REVIEW_SUFFIX) {
                    if !value.is_empty() {
                        review_vars.push((name, value));
                    }
                } else if fragment.ends_with(DOMAIN_READERS_SUFFIX) {
                    if !value.is_empty() {
                        readers_vars.push((name, value));
                    }
                } else {
                    domain_vars.push((name, value));
                }
                continue;
            }
            // Reserved or read elsewhere: skip without a word.
            if is_reserved(&name) {
                continue;
            }
            // Any other `CRYSTALLINE_*` name: warn, never fail. A strict
            // allowlist would make an older binary reject a newer image's
            // environment, so version skew stays tolerant.
            tracing::warn!("ignoring unrecognized environment variable {name}");
        }

        // The combined backend-and-url check env gets eagerly, so a container
        // with a mismatched pair dies at startup naming both variables rather
        // than at the first store open. `iam_auth` is left out: the backend
        // it needs may come from config.yaml, which this check does not see,
        // and the store open checks the whole block. `iam_host` was checked
        // by its setter above, naming its own variable.
        let mut pair = scratch.database();
        pair.iam_auth = None;
        pair.validate().map_err(|e| {
            OverlayError(format!(
                "invalid environment variables CRYSTALLINE_DATABASE_BACKEND and CRYSTALLINE_DATABASE_URL: {e}"
            ))
        })?;

        // Only the numbers are checked here: whether the block is whole and
        // passes the file's checks depends on the configuration it lands
        // on, so that check runs where the two meet (see `embeddings_over`).
        let embeddings = EnvEmbeddings::from_vars(&embeddings_vars)?;

        let domains = resolve_env_domains(domain_vars, origin_vars, review_vars, readers_vars)?;

        let github_app = github_app_from(&app_vars)?;
        let github_app_vars = GITHUB_APP_ENVS
            .iter()
            .filter(|(var, _)| app_vars.contains_key(var))
            .map(|(var, key)| (*key, file_sourced_var(&file_sourced, var)))
            .collect();

        Ok(EnvOverlay {
            settings,
            domains,
            github_token,
            github_app,
            github_app_vars,
            config_path,
            embeddings,
            file_sourced,
        })
    }

    /// Parse an overlay from the live process environment. The feature's sole
    /// ambient read: every other entry point takes an injected iterator.
    pub fn from_process_env() -> Result<EnvOverlay, OverlayError> {
        EnvOverlay::from_vars(std::env::vars())
    }

    /// Whether the overlay carries nothing: no setting override, no env
    /// domain, no GitHub token, no config path and no embeddings variable. A no-op overlay leaves the
    /// file config untouched.
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty()
            && self.domains.is_empty()
            && self.github_token.is_none()
            && self.github_app.is_none()
            && self.config_path.is_none()
            && self.embeddings.set.is_empty()
    }

    /// Apply the overlay to a file config, returning the effective config.
    /// Every value was validated at parse time, so replaying it here cannot
    /// fail; a failure would be a bug, not bad input, hence the panic.
    ///
    /// Domains merge last, after the settings: an env domain overwrites a file
    /// entry of the same name (keeping the file entry's position in the map),
    /// so `CRYSTALLINE_DOMAIN_X` wins over a `config.yaml` domain `x`.
    pub fn apply(&self, file: &GlobalConfig) -> GlobalConfig {
        let mut effective = file.clone();
        for (key, value) in &self.settings {
            if let Err(e) = settings::apply(&mut effective, key, value) {
                panic!(
                    "env overlay value for '{key}' was validated at parse time but failed to apply now: {e}"
                );
            }
        }
        // The load refused a block the variables cannot make, so this only
        // fails when the file changed under a running process. Then the
        // file's own block stays, as if the variables were not there.
        // Over the file's own block, as the load checked it: the variable for
        // `acceleration` is a setting, applied above, and its value stays.
        if !self.embeddings.set.is_empty()
            && let Ok(Some(mut block)) = self.embeddings_over(file.embeddings.as_ref())
        {
            block.acceleration = effective.embeddings.and_then(|e| e.acceleration);
            effective.embeddings = Some(block);
        }
        for (name, env_domain) in &self.domains {
            effective
                .domains
                .insert(name.clone(), env_domain.entry.clone());
        }
        // A `service.public_url` no validator ever saw - hand-edited into the
        // config file - is dropped here, so no reader of the effective config
        // can hand out an address a browser cannot open. Silent, because
        // `apply` runs on every re-read: the line is said once, at load.
        settings::drop_unusable_public_url(&mut effective);
        effective
    }

    /// The `embeddings` block the `CRYSTALLINE_EMBEDDINGS_*` variables make
    /// over `file`, the block the configuration carries. Each variable wins
    /// over the same key; a key no variable sets keeps the file's value. With
    /// no file block the variables make the block alone, so the provider and
    /// the model must both be set. The result goes through the same checks a
    /// file block does ([`config::EmbeddingsConfig::check`]), and a refusal
    /// names the variables that were set. No variable set returns `file` as
    /// it is.
    pub fn embeddings_over(
        &self,
        file: Option<&config::EmbeddingsConfig>,
    ) -> Result<Option<config::EmbeddingsConfig>, OverlayError> {
        let env = &self.embeddings;
        if env.set.is_empty() {
            return Ok(file.cloned());
        }
        let mut block = match (file, &env.provider, &env.model) {
            (Some(file), _, _) => file.clone(),
            (None, Some(provider), Some(model)) => config::EmbeddingsConfig {
                provider: provider.clone(),
                model: model.clone(),
                endpoint: None,
                api_key_env: None,
                region: None,
                dimensions: None,
                background_requests_per_minute: None,
                acceleration: None,
            },
            (None, _, _) => {
                return Err(OverlayError(format!(
                    "invalid environment {}: the configuration has no embeddings block, so CRYSTALLINE_EMBEDDINGS_PROVIDER and CRYSTALLINE_EMBEDDINGS_MODEL must both be set",
                    env.named()
                )));
            }
        };
        if let Some(provider) = &env.provider {
            block.provider = provider.clone();
        }
        if let Some(model) = &env.model {
            block.model = model.clone();
        }
        if env.endpoint.is_some() {
            block.endpoint = env.endpoint.clone();
        }
        if env.api_key_env.is_some() {
            block.api_key_env = env.api_key_env.clone();
        }
        if env.region.is_some() {
            block.region = env.region.clone();
        }
        if env.dimensions.is_some() {
            block.dimensions = env.dimensions;
        }
        if env.background_requests_per_minute.is_some() {
            block.background_requests_per_minute = env.background_requests_per_minute;
        }
        block
            .check()
            .map_err(|e| OverlayError(format!("invalid environment {}: {e}", env.named())))?;
        // A block that names no model and holds `acceleration` may have been
        // made by that key alone, so it cannot carry a remote provider by
        // itself. One without the key is taken as it always was.
        if file.is_some_and(|f| f.names_no_model() && f.acceleration.is_some())
            && block.provider != "local"
            && block.model.is_empty()
        {
            return Err(OverlayError(format!(
                "invalid environment {}: embeddings.model is not set, so CRYSTALLINE_EMBEDDINGS_MODEL must name a model for the provider {}",
                env.named(),
                block.provider
            )));
        }
        Ok(Some(block))
    }

    /// Whether an environment variable currently overrides `key`.
    pub fn overrides_key(&self, key: &str) -> bool {
        self.settings.iter().any(|(k, _)| k == key)
    }

    /// The env-defined domain named `name`, if the environment defines one.
    pub fn env_domain(&self, name: &str) -> Option<&EnvDomain> {
        self.domains.get(name)
    }

    /// Every env-defined domain as `(name, definition)`, in the order the
    /// variables were seen.
    pub fn env_domains(&self) -> impl Iterator<Item = (&String, &EnvDomain)> {
        self.domains.iter()
    }

    /// The names of env-defined domains that shadow a file entry of the same
    /// name, so a caller can warn once at daemon startup (rather than on every
    /// `apply`, which runs repeatedly). Empty when no env domain collides with
    /// the file config.
    pub fn shadowed_domains(&self, file: &GlobalConfig) -> Vec<&str> {
        self.domains
            .keys()
            .filter(|name| file.domains.contains_key(name.as_str()))
            .map(String::as_str)
            .collect()
    }

    /// The config file path from [`CONFIG_PATH_ENV`], if set.
    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    /// The GitHub token from [`GITHUB_TOKEN_ENV`], if the environment set
    /// one. `Engine::github_credential` checks this before the keyring and
    /// the file store; nothing else in the process reads
    /// `CRYSTALLINE_GITHUB_TOKEN` directly.
    pub fn github_token(&self) -> Option<&str> {
        self.github_token.as_deref()
    }

    /// The GitHub App from the `CRYSTALLINE_GITHUB_APP_*` variables, if the
    /// environment set any. `Err` carries a sentence for an id or a private
    /// key that cannot be used; a missing required variable never gets here,
    /// it stops the start. Environment-supplied, so read-only: nothing saves
    /// it and it wins over a saved App.
    ///
    /// `effective_api_url` is `github.api_url` from the effective config
    /// (file plus this overlay), which decides `AppCredentials.host`:
    /// `github.com`, or the bare Enterprise Server host. The overlay alone
    /// cannot know it, so no accessor guesses.
    pub fn github_app(
        &self,
        effective_api_url: Option<&str>,
    ) -> Option<Result<AppCredentials, String>> {
        let host =
            origin::token_host(effective_api_url).unwrap_or_else(|| "github.com".to_string());
        self.github_app.clone().map(|app| {
            app.map(|mut credentials| {
                credentials.host = host;
                credentials
            })
        })
    }

    /// Every active override as `(variable, key, display value)`, for surfacing
    /// in `doctor` and the like: first the setting overrides, then the
    /// `CRYSTALLINE_EMBEDDINGS_*` variables (keyed `embeddings.<key>`, shown
    /// as set, since none is secret), then the env-defined domains (keyed `domain.<name>`, their path as the display
    /// value), then the GitHub token, if set (keyed `github.token`).
    ///
    /// Every credential is rendered as `(set)` rather than shown: which keys
    /// those are is the registry's call ([`settings::is_secret_key`], the same
    /// answer `config show` masks by), so this list never drifts from it -
    /// `database.url` and the OIDC client secret are two of them today, and a
    /// key added to the registry as a secret is masked here without this
    /// sentence being touched. A domain path carries no secret and is shown
    /// as-is.
    pub fn active_overrides(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = self
            .settings
            .iter()
            .map(|(key, value)| {
                let display = if settings::is_secret_key(key) {
                    settings::SECRET_DISPLAY.to_string()
                } else {
                    value.clone()
                };
                (self.shown_var(env_var_for(key)), key.clone(), display)
            })
            .collect();
        for (var, key, value) in &self.embeddings.set {
            out.push((
                (*var).to_string(),
                format!("embeddings.{key}"),
                value.clone(),
            ));
        }
        for (name, env_domain) in &self.domains {
            let path = env_domain
                .entry
                .file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            out.push((env_domain.var.clone(), format!("domain.{name}"), path));
        }
        if self.github_token.is_some() {
            out.push((
                self.shown_var(GITHUB_TOKEN_ENV.to_string()),
                "github.token".to_string(),
                "(set)".to_string(),
            ));
        }
        for (key, var) in &self.github_app_vars {
            out.push((
                var.clone(),
                format!("github.app.{key}"),
                "(set)".to_string(),
            ));
        }
        out
    }

    /// The variable to name for `plain`: its `_FILE` form when the value
    /// came from a file.
    fn shown_var(&self, plain: String) -> String {
        self.file_sourced
            .iter()
            .find(|(p, _)| *p == plain)
            .map(|(_, file)| file.clone())
            .unwrap_or(plain)
    }
}

/// Every `CRYSTALLINE_GITHUB_APP_*` variable with the `github.app.<key>` it is
/// documented as, in the order a message lists them.
const GITHUB_APP_ENVS: [(&str, &str); 5] = [
    (GITHUB_APP_ID_ENV, "id"),
    (GITHUB_APP_CLIENT_ID_ENV, "client_id"),
    (GITHUB_APP_CLIENT_SECRET_ENV, "client_secret"),
    (GITHUB_APP_PRIVATE_KEY_ENV, "private_key"),
    (GITHUB_APP_WEBHOOK_SECRET_ENV, "webhook_secret"),
];

/// The variable to name for `plain`: its `_FILE` form when the value came
/// from a file.
fn file_sourced_var(file_sourced: &[(String, String)], plain: &str) -> String {
    file_sourced
        .iter()
        .find(|(p, _)| p == plain)
        .map(|(_, file)| file.clone())
        .unwrap_or_else(|| plain.to_string())
}

/// Builds the App from the variables that were set. None set is no App; some
/// set without the id, the client id and the private key is fatal, naming
/// what is missing, because a half-configured App would otherwise sit unused
/// without a word. An unusable id or key is reported as `Err` for the caller
/// to surface, never with the value in it.
fn github_app_from(
    vars: &HashMap<&'static str, String>,
) -> Result<Option<Result<AppCredentials, String>>, OverlayError> {
    if vars.is_empty() {
        return Ok(None);
    }
    let missing: Vec<&str> = [
        GITHUB_APP_ID_ENV,
        GITHUB_APP_CLIENT_ID_ENV,
        GITHUB_APP_PRIVATE_KEY_ENV,
    ]
    .into_iter()
    .filter(|var| !vars.contains_key(var))
    .collect();
    if !missing.is_empty() {
        return Err(OverlayError(format!(
            "GitHub App environment is incomplete: set {} too (an App needs an id, a client id and a private key together)",
            missing.join(" and ")
        )));
    }
    let private_key = vars[GITHUB_APP_PRIVATE_KEY_ENV].clone();
    let Ok(app_id) = vars[GITHUB_APP_ID_ENV].trim().parse::<u64>() else {
        return Ok(Some(Err(format!(
            "{GITHUB_APP_ID_ENV} must be the App's numeric id"
        ))));
    };
    if let Err(e) = crystalline_remote::github::app::AppKey::from_pem(&private_key) {
        return Ok(Some(Err(format!("{GITHUB_APP_PRIVATE_KEY_ENV}: {e}"))));
    }
    Ok(Some(Ok(AppCredentials {
        app_id,
        client_id: vars[GITHUB_APP_CLIENT_ID_ENV].clone(),
        client_secret: vars.get(GITHUB_APP_CLIENT_SECRET_ENV).cloned(),
        private_key,
        webhook_secret: vars.get(GITHUB_APP_WEBHOOK_SECRET_ENV).cloned(),
        slug: None,
        host: String::new(),
    })))
}

/// Name and value pairs, the shape [`resolve_file_secrets`] takes and returns.
type VarPairs = Vec<(String, String)>;

/// Resolves the `_FILE` forms of the file-backed secrets
/// ([`crystalline_core::secret_env::FILE_BACKED`]) over the collected
/// variables. Returns the variables with both forms of each of the three
/// replaced by the plain variable carrying the resolved value, plus the
/// (plain, file variable) pairs that came from a file.
fn resolve_file_secrets(
    vars: VarPairs,
    read: &impl Fn(&Path) -> std::io::Result<String>,
) -> Result<(VarPairs, VarPairs), OverlayError> {
    use crystalline_core::secret_env::{FILE_BACKED, file_var, secret_source};

    let lookup: HashMap<String, String> = vars.iter().cloned().collect();
    let var = |k: &str| lookup.get(k).cloned();
    let mut resolved = Vec::new();
    let mut file_sourced = Vec::new();
    for plain in FILE_BACKED {
        let Some(source) = secret_source(plain, &var).map_err(OverlayError)? else {
            continue;
        };
        // The path the file form names, kept for the empty-file refusal.
        let file_path = source.from_file().then(|| {
            (
                source.var().to_string(),
                var(source.var()).unwrap_or_default(),
            )
        });
        if let Some((file_var, _)) = &file_path {
            file_sourced.push((plain.to_string(), file_var.clone()));
        }
        let value = source.resolve(read).map_err(OverlayError)?;
        // A file that holds nothing but its line break would read as unset
        // without a word, while the setup token and the admin pair refuse
        // it: refuse it here too, naming the variable and the path.
        if let Some((file_var, path)) = file_path
            && value.is_empty()
        {
            return Err(OverlayError(format!(
                "{file_var} names {path}, which is empty"
            )));
        }
        resolved.push((plain.to_string(), value));
    }
    let consumed = |name: &str| {
        FILE_BACKED
            .iter()
            .any(|plain| name == *plain || name == file_var(plain))
    };
    let mut out: Vec<(String, String)> = vars.into_iter().filter(|(n, _)| !consumed(n)).collect();
    out.extend(resolved);
    Ok((out, file_sourced))
}

/// Resolves the collected `CRYSTALLINE_DOMAIN_*` variables into the overlay's
/// domain map: every domain-definition variable becomes a file [`DomainEntry`],
/// then every `_ORIGIN` variable attaches a parsed [`OriginConfig`] to its base
/// domain and every `_REVIEW` variable puts its base domain in review mode. An
/// attachment with no matching base domain, an invalid name, an empty path, a
/// malformed origin value or a review value that names no mode is fatal, each
/// error naming the offending variable.
fn resolve_env_domains(
    domain_vars: Vec<(String, String)>,
    origin_vars: Vec<(String, String)>,
    review_vars: Vec<(String, String)>,
    readers_vars: Vec<(String, String)>,
) -> Result<IndexMap<String, EnvDomain>, OverlayError> {
    let mut domains: IndexMap<String, EnvDomain> = IndexMap::new();
    // The `<NAME>` fragment (for example `TEAM_KNOWLEDGE`) to the mapped domain
    // name, so an `_ORIGIN` attachment finds the domain its base defines.
    let mut fragment_to_name: HashMap<String, String> = HashMap::new();

    for (var, value) in domain_vars {
        // The fragment after `CRYSTALLINE_DOMAIN_` names the domain.
        let fragment = var
            .strip_prefix(DOMAIN_ENV_PREFIX)
            .expect("collected with the domain prefix");
        if fragment.is_empty()
            || !fragment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(OverlayError(format!(
                "invalid environment variable {var}: the domain name must be non-empty and use only letters, digits and underscores"
            )));
        }
        if value.trim().is_empty() {
            return Err(OverlayError(format!(
                "invalid environment variable {var}: the domain path must not be empty"
            )));
        }
        // The mapped domain name: lowercased with underscores turned to
        // hyphens, so it never collides with a slug Crystalline itself
        // generates (slugs never carry underscores).
        let name = fragment.to_ascii_lowercase().replace('_', "-");
        let entry =
            DomainEntry::file(config::expand_tilde(&value)).with_name_origin(NameOrigin::Explicit);
        fragment_to_name.insert(fragment.to_string(), name.clone());
        domains.insert(
            name,
            EnvDomain {
                var: var.clone(),
                entry,
                readers: None,
            },
        );
    }

    for (var, value) in origin_vars {
        let fragment = var
            .strip_prefix(DOMAIN_ENV_PREFIX)
            .expect("collected with the domain prefix");
        // The base fragment is the name with the `_ORIGIN` suffix removed.
        let base = fragment
            .strip_suffix(DOMAIN_ORIGIN_SUFFIX)
            .expect("collected by its origin suffix");
        let Some(name) = fragment_to_name.get(base) else {
            return Err(OverlayError(format!(
                "environment variable {var} has no matching {DOMAIN_ENV_PREFIX}{base}"
            )));
        };
        let origin = parse_env_origin(&value)
            .map_err(|e| OverlayError(format!("invalid environment variable {var}: {e}")))?;
        domains
            .get_mut(name)
            .expect("name recorded when the base domain was resolved")
            .entry
            .origin = Some(origin);
    }

    for (var, value) in review_vars {
        let fragment = var
            .strip_prefix(DOMAIN_ENV_PREFIX)
            .expect("collected with the domain prefix");
        let base = fragment
            .strip_suffix(DOMAIN_REVIEW_SUFFIX)
            .expect("collected by its review suffix");
        let Some(name) = fragment_to_name.get(base) else {
            return Err(OverlayError(format!(
                "environment variable {var} has no matching {DOMAIN_ENV_PREFIX}{base}"
            )));
        };
        if value.trim() != REVIEW_OVERLAY_VALUE {
            return Err(OverlayError(format!(
                "invalid environment variable {var}: review mode is '{REVIEW_OVERLAY_VALUE}', the \
                 mode where every write joins its author's own draft; unset the variable for a \
                 domain that takes changes directly"
            )));
        }
        domains
            .get_mut(name)
            .expect("name recorded when the base domain was resolved")
            .entry
            .review = Some(ReviewMode::Overlay);
    }

    for (var, value) in readers_vars {
        let fragment = var
            .strip_prefix(DOMAIN_ENV_PREFIX)
            .expect("collected with the domain prefix");
        let base = fragment
            .strip_suffix(DOMAIN_READERS_SUFFIX)
            .expect("collected by its readers suffix");
        let Some(name) = fragment_to_name.get(base) else {
            return Err(OverlayError(format!(
                "environment variable {var} has no matching {DOMAIN_ENV_PREFIX}{base}"
            )));
        };
        let domain = domains
            .get_mut(name)
            .expect("name recorded when the base domain was resolved");
        // Readers belong to a team domain: on one with no origin the value
        // would say something nothing reads.
        if domain.entry.origin.is_none() {
            return Err(OverlayError(format!(
                "environment variable {var} has no matching {DOMAIN_ENV_PREFIX}{base}{DOMAIN_ORIGIN_SUFFIX}: \
                 who may read a domain is said for a team domain only"
            )));
        }
        let Some(readers) = crate::params::Readers::parse(&value) else {
            return Err(OverlayError(format!(
                "invalid environment variable {var}: say shared (everyone signed in) or private \
                 (only people with access on GitHub)"
            )));
        };
        domain.readers = Some(readers);
    }

    Ok(domains)
}

/// Parses a `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` value,
/// `owner/repo[/subpath][@branch]`, into an [`OriginConfig`]. An optional
/// `@branch` is split off the last `@` (an empty branch is an error), then the
/// `owner/repo[/subpath]` remainder is parsed the same way the CLI `--origin`
/// flag is, and checked with the same shared rules every other surface
/// applies ([`crystalline_remote::validate_repo`] and
/// [`crystalline_remote::validate_repo_path`]): a repository name GitHub
/// cannot have, or a subpath with a `..`, `.` or empty segment, a backslash
/// or a `%`, fails the load. `poll_secs` is left unset: an env-origin domain
/// defers to the global `github.poll_secs`.
fn parse_env_origin(value: &str) -> Result<OriginConfig, String> {
    let (repo_spec, branch) = match value.rsplit_once('@') {
        Some((_, "")) => {
            return Err("the branch after '@' must not be empty".to_string());
        }
        Some((repo_spec, branch)) => (repo_spec, Some(branch.to_string())),
        None => (value, None),
    };
    let (repo, subpath) = origin::parse_origin_spec(repo_spec)?;
    crystalline_remote::validate_repo(&repo).map_err(|e| e.to_string())?;
    if let Some(path) = subpath.as_deref() {
        crystalline_remote::validate_repo_path(path).map_err(|e| e.to_string())?;
    }
    Ok(OriginConfig {
        repo,
        path: subpath,
        branch,
        poll_secs: None,
    })
}

/// Whether `name` is a reserved `CRYSTALLINE_*` variable that is skipped
/// silently rather than warned about: read outside the registry, not handled
/// here. Env-domain variables and [`GITHUB_TOKEN_ENV`] are not reserved: both
/// are parsed into real `EnvOverlay` state before this check ever runs.
fn is_reserved(name: &str) -> bool {
    RESERVED_VARS.contains(&name)
}

/// The environment variable a registry key maps to. Every stored setting key
/// is a registry key, so the lookup always hits; the mechanical fallback keeps
/// the function total.
fn env_var_for(key: &str) -> String {
    settings::registry()
        .iter()
        .find(|s| s.key == key)
        .map(|s| s.env_var())
        .unwrap_or_else(|| format!("CRYSTALLINE_{}", key.replace('.', "_").to_uppercase()))
}

/// Where the persisted configuration lives, decided by [`load`] from the
/// bootstrap `database` block without reading any database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigMode {
    /// The whole configuration is `config.yaml`, as it always was.
    File,
    /// The configuration is a document in Postgres on top of `config.yaml`,
    /// which becomes a read-only base. The document is fetched by whoever
    /// needs it and handed over with [`LoadedConfig::attach_document`].
    Document,
}

/// A config resolved through the single load chokepoint: the file truth, the
/// effective config (file plus overlay) and the overlay itself, plus the
/// resolved file path persistence writes back to.
///
/// In [`ConfigMode::Document`] the layers move once a document is attached:
/// `file` becomes the document (what persistence writes), `base` holds the
/// parsed `config.yaml` and `effective` is the overlay applied to the two
/// merged. Until then the struct reads as it does in file mode.
pub struct LoadedConfig {
    /// The resolved config file path: the `--config` flag, else
    /// [`CONFIG_PATH_ENV`], else the default global path. Every persist writes
    /// here in file mode; in document mode it is the read-only base.
    pub path: PathBuf,
    /// The persisted truth, a missing file reading as the default config: the
    /// file in file mode, the attached document in document mode. This is
    /// what persistence writes and never carries an env value.
    pub file: GlobalConfig,
    /// The effective config, `overlay.apply(&file)`, with the base merged in
    /// underneath in document mode. Every runtime read uses this.
    pub effective: GlobalConfig,
    /// The parsed environment overlay.
    pub overlay: EnvOverlay,
    /// Where the configuration lives.
    pub mode: ConfigMode,
    /// The parsed `config.yaml` under an attached document; `None` in file
    /// mode and before a document is attached.
    pub base: Option<GlobalConfig>,
    /// The attached document store; `None` in file mode and before a
    /// document is attached.
    pub document: Option<std::sync::Arc<dyn crate::persisted::ConfigDocument>>,
}

impl LoadedConfig {
    /// Take over the configuration document `body` (`None` when none is
    /// stored yet) read from `doc`: the file read at load becomes the
    /// read-only base, the document becomes the persisted truth and the
    /// effective config is recomputed over both. A body that does not read
    /// as a configuration is an error, never an empty document, so a later
    /// save cannot overwrite what is stored. In file mode this is an error.
    pub fn attach_document(
        &mut self,
        doc: std::sync::Arc<dyn crate::persisted::ConfigDocument>,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<()> {
        if self.mode != ConfigMode::Document {
            anyhow::bail!("the configuration is kept in config.yaml, not in the database");
        }
        let document = match body {
            Some(body) => crate::persisted::config_from_document(body)?.0,
            None => GlobalConfig::default(),
        };
        // A second attach replaces the document and keeps the base it had.
        let merged = crate::persisted::merge(self.base.as_ref().unwrap_or(&self.file), &document)?;
        // The embeddings check `load` leaves to this point in document mode,
        // where the document may carry the block the variables land on. It
        // runs before anything moves, so a refusal attaches nothing.
        self.overlay.embeddings_over(merged.embeddings.as_ref())?;
        let base = match self.base.take() {
            Some(base) => base,
            None => std::mem::take(&mut self.file),
        };
        self.effective = self.overlay.apply(&merged);
        self.file = document;
        self.base = Some(base);
        self.document = Some(doc);
        Ok(())
    }

    /// Where a write of [`LoadedConfig::file`] goes: the config file in file
    /// mode, the attached document in document mode. Document mode without
    /// an attached document is refused, so nothing is written into the
    /// read-only base by mistake.
    pub fn persisted(&self) -> anyhow::Result<crate::persisted::PersistedConfig> {
        use crate::persisted::PersistedConfig;
        match (self.mode, &self.document) {
            (ConfigMode::File, _) => Ok(PersistedConfig::File(self.path.clone())),
            (ConfigMode::Document, Some(doc)) => Ok(PersistedConfig::Document {
                doc: doc.clone(),
                base: self.path.is_file().then(|| self.path.clone()),
            }),
            (ConfigMode::Document, None) => anyhow::bail!(
                "the configuration is kept in the database and was not read yet, so it cannot be changed here"
            ),
        }
    }

    /// The registrations and settings the persisted layers give together,
    /// without the environment: the file in file mode, the base with the
    /// document merged on top in document mode. What a registration checks a
    /// new name against.
    pub fn persisted_view(&self) -> anyhow::Result<std::borrow::Cow<'_, GlobalConfig>> {
        Ok(match &self.base {
            Some(base) => std::borrow::Cow::Owned(crate::persisted::merge(base, &self.file)?),
            None => std::borrow::Cow::Borrowed(&self.file),
        })
    }

    /// The name table this configuration alone gives, for a command that
    /// opens no index: over the effective configuration, environment domains
    /// included, each file domain's canonical name read off its MANIFEST and
    /// a virtual domain's local name only (its declared name lives in the
    /// database).
    pub fn name_table(&self) -> crystalline_core::names::NameTable {
        crystalline_core::names::NameTable::from_config(
            &self.effective,
            &std::collections::BTreeMap::new(),
        )
    }
}

/// The single load chokepoint every `GlobalConfig` load routes through: parse
/// the overlay from the process environment, resolve the config path, read the
/// file (a missing file reading as the default) and layer the overlay on top.
/// An overlay parse error is returned as-is, so a caller that fails fast aborts
/// with the variable-naming message.
///
/// The [`ConfigMode`] is decided here from the effective `database` block:
/// Postgres keeps the configuration in a document. Nothing is read from the
/// database here; a caller that needs the document attaches it with
/// [`LoadedConfig::attach_document`].
pub fn load(flag: Option<&Path>) -> anyhow::Result<LoadedConfig> {
    load_with_overlay(flag, EnvOverlay::from_process_env()?)
}

/// [`load`] with the overlay already parsed, the seam the tests use.
fn load_with_overlay(flag: Option<&Path>, overlay: EnvOverlay) -> anyhow::Result<LoadedConfig> {
    let path = resolve_config_path(flag, overlay.config_path())?;
    let file = load_file(&path)?;
    // The file's own copy of the key, which no validator saw on its way in.
    // `apply` drops it below; this is where it is said, once per load.
    if let Some(warning) = file
        .service_public_url()
        .and_then(settings::unusable_public_url_warning)
    {
        tracing::warn!("{warning}");
    }
    let effective = overlay.apply(&file);
    let mode = config_mode(&effective);
    // A block the embeddings variables cannot make stops the start, naming
    // them. In document mode the document may carry the block, so the check
    // waits for `attach_document`.
    if mode == ConfigMode::File {
        overlay.embeddings_over(file.embeddings.as_ref())?;
    }
    Ok(LoadedConfig {
        path,
        file,
        effective,
        overlay,
        mode,
        base: None,
        document: None,
    })
}

/// The mode an effective configuration's `database` block selects.
pub fn config_mode(effective: &GlobalConfig) -> ConfigMode {
    match effective.database().backend {
        config::DatabaseBackend::Postgres => ConfigMode::Document,
        config::DatabaseBackend::Turso => ConfigMode::File,
    }
}

/// Resolve the config file path by precedence: the `--config` flag, then
/// [`CONFIG_PATH_ENV`], then the default global path. Pure and unit-testable;
/// the ambient read that produces `env_config` happens in [`load`].
pub fn resolve_config_path(
    flag: Option<&Path>,
    env_config: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    if let Some(p) = flag {
        return Ok(p.to_path_buf());
    }
    if let Some(p) = env_config {
        return Ok(p.to_path_buf());
    }
    config::global_config_path()
        .map_err(|e| anyhow::anyhow!("could not resolve the default config path: {e}"))
}

/// Read a config file, treating a missing file as the default config. For the
/// start and for the callers that write or delete on the answer. A running
/// engine's look at the file for new domains goes through
/// [`crate::config_read::ConfigReader`] instead, which also tells a path it
/// cannot look at from no file. Neither error quotes a value of the file.
pub fn load_file(path: &Path) -> anyhow::Result<GlobalConfig> {
    if path.is_file() {
        crate::config_read::load_yaml_without_values(path)
            .map_err(|e| anyhow::anyhow!("failed to load config {}: {e}", path.display()))
    } else {
        Ok(GlobalConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystalline_core::config::{DatabaseBackend, ShareIdentityMode};

    /// The start, the CLI and a registration read the file with this. The
    /// path and the reason are said, a value of the file is not.
    #[test]
    fn a_file_that_does_not_load_is_refused_without_its_values() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        assert_eq!(load_file(&path).unwrap(), GlobalConfig::default());
        std::fs::write(&path, "domains: {}\ndatabase: postgres://u:hunter2@h/db\n").unwrap();
        for error in [
            load_file(&path).unwrap_err(),
            load_with_overlay(Some(&path), EnvOverlay::default())
                .err()
                .unwrap(),
        ] {
            let said = format!("{error:#} {error:?}");
            assert!(!said.contains("hunter2"), "{said}");
            let start = format!(
                "failed to load config {}: config yaml error: ",
                path.display()
            );
            assert!(said.starts_with(&start), "{said}");
            assert!(
                said.contains("database: invalid type: string, expected struct"),
                "{said}"
            );
            assert!(said.contains(" at line 2 column "), "{said}");
        }
        std::fs::write(&path, "domains: {}\n").unwrap();
        assert_eq!(load_file(&path).unwrap(), GlobalConfig::default());
    }

    /// A Postgres configuration decides document mode and nothing connects:
    /// the URL points at an address that never answers, and the load still
    /// returns at once, with no document attached.
    #[test]
    fn load_never_touches_postgres() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(
            &path,
            "database:\n  backend: postgres\n  url: postgres://u:p@10.255.255.1:5432/db?connect_timeout=30\n",
        )
        .unwrap();
        let started = std::time::Instant::now();
        let loaded = load(Some(&path)).unwrap();
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_millis(100), "{took:?}");
        assert_eq!(loaded.mode, ConfigMode::Document);
        assert!(loaded.document.is_none() && loaded.base.is_none());
        assert!(loaded.persisted().is_err());
        // A Turso configuration stays in file mode.
        std::fs::write(&path, "domains: {}\n").unwrap();
        assert_eq!(load(Some(&path)).unwrap().mode, ConfigMode::File);
    }

    /// Attaching a document moves the file to the base and recomputes the
    /// effective configuration over both; a body that does not read as a
    /// configuration is an error and attaches nothing.
    #[test]
    fn attach_document_merges_and_refuses_an_invalid_body() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(
            &path,
            "database:\n  backend: postgres\n  url: postgres://h/db\ndomains:\n  base-one:\n    kind: virtual\n",
        )
        .unwrap();
        let mut loaded = load(Some(&path)).unwrap();
        let doc = std::sync::Arc::new(crate::persisted::MemoryDocument::default());
        let err = loaded
            .attach_document(doc.clone(), Some(serde_json::json!({ "domains": 7 })))
            .unwrap_err();
        assert!(err.to_string().contains("invalid"), "{err}");
        assert!(loaded.document.is_none());
        loaded
            .attach_document(
                doc,
                Some(serde_json::json!({ "domains": { "doc-one": { "kind": "virtual" } } })),
            )
            .unwrap();
        let names: Vec<_> = loaded.effective.domains.keys().cloned().collect();
        assert_eq!(names, ["base-one", "doc-one"]);
        assert_eq!(loaded.file.domains.len(), 1);
        assert!(
            loaded
                .base
                .as_ref()
                .unwrap()
                .domains
                .contains_key("base-one")
        );
        assert!(
            loaded.effective.database.is_some(),
            "the base keeps the database block"
        );
        assert!(matches!(
            loaded.persisted().unwrap(),
            crate::persisted::PersistedConfig::Document { base: Some(_), .. }
        ));
    }

    fn overlay(pairs: &[(&str, &str)]) -> Result<EnvOverlay, OverlayError> {
        EnvOverlay::from_vars(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>(),
        )
    }

    /// The two login throttle variables reach the config the HTTP surface
    /// reads, including the `0` that turns the throttle off - which is what
    /// `docs/deployment.md` promises an operator who sets it in a compose
    /// file. `0` is not an empty value, so the "empty reads as unset" rule
    /// above must not swallow it.
    #[test]
    fn the_login_throttle_variables_reach_the_config() {
        let ov = overlay(&[
            ("CRYSTALLINE_AUTH_LOGIN_FREE_ATTEMPTS", "5"),
            ("CRYSTALLINE_AUTH_LOGIN_MAX_DELAY", "0"),
        ])
        .unwrap();
        let effective = ov.apply(&GlobalConfig::default());
        assert_eq!(effective.auth_login_free_attempts(), 5);
        assert!(
            effective.auth_login_max_delay().is_zero(),
            "zero must reach the config as zero rather than as unset"
        );
    }

    /// A public url that cannot work never takes the instance down. The key
    /// is loaded as unset and the address is derived per caller, exactly as an
    /// absent key is: the container image binds `0.0.0.0`, so an operator who
    /// copies that bind into this variable would otherwise have a daemon that
    /// never starts.
    #[test]
    fn a_public_url_that_cannot_work_loads_as_unset_rather_than_failing() {
        for bad in [
            "http://0.0.0.0:7411",
            "http://[::]:7411",
            "kb.example.com",
            "https://kb.example.com/api",
        ] {
            let ov = overlay(&[("CRYSTALLINE_SERVICE_PUBLIC_URL", bad)])
                .unwrap_or_else(|e| panic!("'{bad}' must not fail the load: {e}"));
            assert!(
                !ov.overrides_key("service.public_url"),
                "'{bad}' is not an override, it is a value that was dropped"
            );
            assert_eq!(
                ov.apply(&GlobalConfig::default()).service_public_url(),
                None,
                "'{bad}' loads as unset"
            );
        }

        // A value that works is untouched by any of this.
        let good =
            overlay(&[("CRYSTALLINE_SERVICE_PUBLIC_URL", "https://kb.example.com")]).unwrap();
        assert!(good.overrides_key("service.public_url"));
        assert_eq!(
            good.apply(&GlobalConfig::default()).service_public_url(),
            Some("https://kb.example.com")
        );
    }

    /// The same rule for a value hand-edited into the config file, which no
    /// validator ever saw: the effective config never carries an address a
    /// browser cannot open, whichever layer it came from.
    #[test]
    fn a_hand_edited_public_url_that_cannot_work_is_dropped_from_the_effective_config() {
        let file = GlobalConfig {
            service: Some(crystalline_core::config::ServiceConfig {
                public_url: Some("http://0.0.0.0:7411".to_string()),
                ..Default::default()
            }),
            ..GlobalConfig::default()
        };
        let effective = EnvOverlay::default().apply(&file);
        assert_eq!(effective.service_public_url(), None);
        assert_eq!(
            file.service_public_url(),
            Some("http://0.0.0.0:7411"),
            "and the file itself is left exactly as the operator wrote it"
        );
    }

    /// A hand-edited value that DOES validate is not left as the operator
    /// wrote it either: it is canonicalised the same way `configure set`
    /// would store it, so every reader compares the same spelling whichever
    /// layer the value came from.
    #[test]
    fn a_hand_edited_public_url_that_validates_is_stored_canonical() {
        let file = GlobalConfig {
            service: Some(crystalline_core::config::ServiceConfig {
                public_url: Some("https://KB.example.com:443/".to_string()),
                ..Default::default()
            }),
            ..GlobalConfig::default()
        };
        let effective = EnvOverlay::default().apply(&file);
        assert_eq!(
            effective.service_public_url(),
            Some("https://kb.example.com")
        );
        assert_eq!(
            file.service_public_url(),
            Some("https://KB.example.com:443/"),
            "and the file itself is left exactly as the operator wrote it"
        );
    }

    #[test]
    fn every_setting_variable_is_recognized_and_applied() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAINS_ROOT", "/srv/knowledge"),
            ("CRYSTALLINE_GITHUB_ENABLED", "true"),
            ("CRYSTALLINE_GITHUB_POLL_SECS", "120"),
            (
                "CRYSTALLINE_GITHUB_API_URL",
                "https://ghe.example.com/api/v3",
            ),
            ("CRYSTALLINE_GITHUB_OAUTH_CLIENT_ID", "client-xyz"),
            ("CRYSTALLINE_GITHUB_STACKS", "false"),
            ("CRYSTALLINE_GITHUB_SHARE_IDENTITY", "personal"),
            ("CRYSTALLINE_GITHUB_AGENT_IDENTITY", "share-bot"),
            ("CRYSTALLINE_SERVICE_READ_ONLY", "true"),
            ("CRYSTALLINE_SERVICE_HTTP", "0.0.0.0:7411"),
            ("CRYSTALLINE_SERVICE_UI", "false"),
            ("CRYSTALLINE_SERVICE_API", "false"),
            (
                "CRYSTALLINE_SERVICE_ALLOWED_HOSTS",
                "muthur.lan,mcp.example.com",
            ),
            ("CRYSTALLINE_SERVICE_PUBLIC_URL", "https://kb.example.com"),
            ("CRYSTALLINE_DATABASE_BACKEND", "postgres"),
            ("CRYSTALLINE_DATABASE_URL", "postgres://u:p@db/crystalline"),
            ("CRYSTALLINE_RECALL_MIN_SCORE", "0.65"),
        ])
        .unwrap();

        for key in [
            "domains_root",
            "github.enabled",
            "github.poll_secs",
            "github.api_url",
            "github.oauth_client_id",
            "github.stacks",
            "github.share_identity",
            "github.agent_identity",
            "service.read_only",
            "service.http",
            "service.ui",
            "service.api",
            "service.allowed_hosts",
            "service.public_url",
            "database.backend",
            "database.url",
            "recall.min_score",
        ] {
            assert!(ov.overrides_key(key), "expected {key} overridden");
        }

        let effective = ov.apply(&GlobalConfig::default());
        assert_eq!(
            effective.domains_root().display().to_string(),
            "/srv/knowledge"
        );
        assert!(effective.github_enabled());
        // The one setting whose default is on, so the env has to be able to
        // turn it off rather than only to restate it.
        assert!(!effective.github_stacks());
        // A headless node configures personal mode and its bot account purely
        // from the environment, with no config file to edit.
        assert_eq!(
            effective.github_share_identity_setting(),
            Some(ShareIdentityMode::Personal)
        );
        assert_eq!(effective.github_agent_identity(), Some("share-bot"));
        assert!(effective.read_only());
        assert!(!effective.ui_enabled());
        assert!(!effective.api_enabled());
        assert_eq!(
            effective
                .service
                .as_ref()
                .and_then(|s| s.allowed_hosts.as_deref()),
            Some(["muthur.lan".to_string(), "mcp.example.com".to_string()].as_slice())
        );
        assert_eq!(
            effective.service_public_url(),
            Some("https://kb.example.com"),
            "the address people open the web UI at arrives from the environment too"
        );
        assert_eq!(effective.database().backend, DatabaseBackend::Postgres);
        assert_eq!(
            effective.database().url.as_deref(),
            Some("postgres://u:p@db/crystalline")
        );
        assert_eq!(effective.recall_min_score(), 0.65);
    }

    /// The env variable carries the whole tri-state value set, booleans
    /// included, so an existing `CRYSTALLINE_SKILLS_SERVE=false` deployment
    /// keeps its behaviour and `auto` is reachable without a config file.
    #[test]
    fn skills_serving_defaults_to_auto_and_the_env_carries_all_three_values() {
        use crystalline_core::config::SkillsServe;
        assert_eq!(
            GlobalConfig::default().skills_serve(),
            SkillsServe::Auto,
            "an unconfigured install decides per connection"
        );
        for (value, expected) in [
            ("false", SkillsServe::Never),
            ("true", SkillsServe::Always),
            ("auto", SkillsServe::Auto),
        ] {
            let ov = overlay(&[("CRYSTALLINE_SKILLS_SERVE", value)]).unwrap();
            assert!(ov.overrides_key("skills.serve"));
            assert_eq!(
                ov.apply(&GlobalConfig::default()).skills_serve(),
                expected,
                "CRYSTALLINE_SKILLS_SERVE={value}"
            );
        }
        assert!(
            overlay(&[("CRYSTALLINE_SKILLS_SERVE", "sometimes")]).is_err(),
            "an unknown value is rejected rather than silently defaulted"
        );
    }

    #[test]
    fn domains_root_is_a_setting_not_an_env_domain() {
        // CRYSTALLINE_DOMAINS_ROOT must be read as the domains_root setting, and
        // never mistaken for a CRYSTALLINE_DOMAIN_<NAME> env-defined domain.
        let ov = overlay(&[("CRYSTALLINE_DOMAINS_ROOT", "/srv/knowledge")]).unwrap();
        assert!(ov.overrides_key("domains_root"));
        assert_eq!(ov.env_domains().count(), 0);
        let effective = ov.apply(&GlobalConfig::default());
        assert_eq!(
            effective.domains_root().display().to_string(),
            "/srv/knowledge"
        );
        assert!(effective.domains.is_empty());
    }

    #[test]
    fn an_empty_value_is_treated_as_unset() {
        let ov = overlay(&[("CRYSTALLINE_GITHUB_ENABLED", "")]).unwrap();
        assert!(!ov.overrides_key("github.enabled"));
        assert!(ov.is_empty());
    }

    /// The `auth.oidc.*` setters refuse an empty value, because `unset` is how
    /// a key is turned off. That refusal must never reach a blanked compose
    /// variable: the empty-is-unset filter runs first, so `VAR=` skips the key
    /// rather than failing startup. Pinned separately because reordering the
    /// two would turn a blank line in a compose file into a daemon that does
    /// not come up.
    #[test]
    fn a_blanked_oidc_variable_is_unset_rather_than_a_startup_failure() {
        let ov = overlay(&[
            ("CRYSTALLINE_AUTH_OIDC_ISSUER", ""),
            ("CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET", ""),
        ])
        .unwrap();
        assert!(!ov.overrides_key("auth.oidc.issuer"));
        assert!(!ov.overrides_key("auth.oidc.client_secret"));
        assert!(ov.is_empty());
    }

    #[test]
    fn an_invalid_value_errors_naming_the_variable() {
        let err = overlay(&[("CRYSTALLINE_GITHUB_POLL_SECS", "10")]).unwrap_err();
        assert!(
            err.to_string().contains("CRYSTALLINE_GITHUB_POLL_SECS"),
            "{err}"
        );
        // The underlying settings message is preserved.
        assert!(err.to_string().contains("60"), "{err}");
    }

    #[test]
    fn an_unknown_crystalline_variable_warns_but_does_not_error() {
        let ov = overlay(&[("CRYSTALLINE_FOO", "bar")]).unwrap();
        assert!(ov.is_empty(), "an unknown variable contributes nothing");
    }

    #[test]
    fn reserved_variables_are_skipped_silently() {
        let ov = overlay(&[
            ("CRYSTALLINE_MODELS_DIR", "/models"),
            ("CRYSTALLINE_HEARTBEAT_SECS", "5"),
            ("CRYSTALLINE_STALE_SECS", "15"),
            ("CRYSTALLINE_TEST_POSTGRES_URL", "postgres://db/test"),
            (CHANNEL_ENV, "mcpb"),
            ("CRYSTALLINE_ACCELERATION", "off"),
            (
                "CRYSTALLINE_TEST_PACKAGE",
                "Claude_1.0.0.0_x64__pzs8sxrjxfjjc",
            ),
            ("CRYSTALLINE_TEST_DAEMON_TASK", "missing"),
            (TEST_PARENT_PID_ENV, "1"),
            (TEST_CONFIG_LOOK_ENV, "0"),
        ])
        .unwrap();
        assert!(
            ov.is_empty(),
            "reserved variables must not become setting overrides"
        );
        assert!(is_reserved("CRYSTALLINE_ACCELERATION"));
        assert!(is_reserved("CRYSTALLINE_TEST_PACKAGE"));
        assert!(is_reserved("CRYSTALLINE_TEST_DAEMON_TASK"));
        assert!(is_reserved("CRYSTALLINE_TEST_PARENT_PID"));
        for name in [
            "CRYSTALLINE_READ_CONNECTIONS",
            "CRYSTALLINE_LOG_FORMAT",
            "CRYSTALLINE_EMBED_THREADS",
            "CRYSTALLINE_EMBED_THREADS_FROM",
        ] {
            assert!(is_reserved(name), "{name}");
        }
        // These seams exist in debug builds only, and so do their
        // reservations (a release binary must not carry the names).
        #[cfg(debug_assertions)]
        for name in [
            "CRYSTALLINE_TEST_UPDATE_API",
            "CRYSTALLINE_TEST_UPDATE_DOWNLOAD",
            "CRYSTALLINE_TEST_UPDATE_KEY",
            "CRYSTALLINE_TEST_UPDATE_METHOD",
            "CRYSTALLINE_TEST_METRICS_SAMPLE",
        ] {
            assert!(is_reserved(name), "{name}");
        }
    }

    #[test]
    fn the_new_variables_are_no_unknown_settings() {
        for name in [
            "CRYSTALLINE_METRICS",
            "CRYSTALLINE_METRICS_DOMAINS",
            "CRYSTALLINE_METRICS_USAGE",
        ] {
            assert!(is_reserved(name), "{name}");
            assert!(overlay(&[(name, "true")]).unwrap().is_empty(), "{name}");
        }
    }

    #[test]
    fn schema_env_maps_to_database_schema() {
        let ov = overlay(&[("CRYSTALLINE_DATABASE_SCHEMA", "team_a")]).unwrap();
        assert!(ov.overrides_key("database.schema"));
        let effective = ov.apply(&GlobalConfig::default());
        assert_eq!(effective.database().schema.as_deref(), Some("team_a"));
    }

    #[test]
    fn invalid_schema_env_names_the_variable() {
        let err = overlay(&[("CRYSTALLINE_DATABASE_SCHEMA", "Team-A")]).unwrap_err();
        assert!(
            err.to_string().contains("CRYSTALLINE_DATABASE_SCHEMA"),
            "{err}"
        );
    }

    #[test]
    fn iam_envs_map_to_the_database_iam_keys() {
        let ov = overlay(&[
            ("CRYSTALLINE_DATABASE_IAM_AUTH", "true"),
            ("CRYSTALLINE_DATABASE_IAM_REGION", "eu-central-1"),
            (
                "CRYSTALLINE_DATABASE_IAM_HOST",
                "kb.abc.eu-central-1.rds.amazonaws.com:5432",
            ),
        ])
        .unwrap();
        for key in [
            "database.iam_auth",
            "database.iam_region",
            "database.iam_host",
        ] {
            assert!(ov.overrides_key(key), "{key}");
        }
        let db = ov.apply(&GlobalConfig::default()).database();
        assert_eq!(db.iam_auth, Some(true));
        assert_eq!(db.iam_region.as_deref(), Some("eu-central-1"));
        assert_eq!(
            db.iam_host.as_deref(),
            Some("kb.abc.eu-central-1.rds.amazonaws.com:5432")
        );
    }

    /// `iam_auth` alone is accepted: the postgres backend it needs may come
    /// from config.yaml, which the eager check does not see.
    #[test]
    fn iam_auth_env_alone_is_not_refused_before_the_file_is_merged() {
        overlay(&[("CRYSTALLINE_DATABASE_IAM_AUTH", "true")]).unwrap();
    }

    #[test]
    fn invalid_iam_envs_name_the_variable() {
        for (var, value) in [
            ("CRYSTALLINE_DATABASE_IAM_AUTH", "yes"),
            ("CRYSTALLINE_DATABASE_IAM_REGION", "EU Central"),
            ("CRYSTALLINE_DATABASE_IAM_HOST", "https://db.example"),
            ("CRYSTALLINE_DATABASE_IAM_HOST", "db.example:0"),
        ] {
            let err = overlay(&[(var, value)]).unwrap_err();
            assert!(err.to_string().contains(var), "{var}: {err}");
        }
    }

    #[test]
    fn postgres_backend_without_a_url_fails_naming_both_variables() {
        let err = overlay(&[("CRYSTALLINE_DATABASE_BACKEND", "postgres")]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CRYSTALLINE_DATABASE_BACKEND"), "{msg}");
        assert!(msg.contains("CRYSTALLINE_DATABASE_URL"), "{msg}");
    }

    #[test]
    fn env_beats_file_and_file_beats_default() {
        // File sets github.enabled false and poll_secs 200; env overrides only
        // enabled. The effective config takes enabled from env, poll_secs from
        // the file and api_url from the built-in default.
        let mut file = GlobalConfig::default();
        settings::apply(&mut file, "github.enabled", "false").unwrap();
        settings::apply(&mut file, "github.poll_secs", "200").unwrap();

        let ov = overlay(&[("CRYSTALLINE_GITHUB_ENABLED", "true")]).unwrap();
        let effective = ov.apply(&file);

        assert!(effective.github_enabled(), "env override wins");
        assert_eq!(
            effective.github.as_ref().unwrap().poll_secs,
            Some(200),
            "file value survives where env is silent"
        );
        assert!(
            effective.github.as_ref().unwrap().api_url.is_none(),
            "the default is untouched where neither layer sets it"
        );
    }

    #[test]
    fn active_overrides_masks_the_database_url() {
        let ov = overlay(&[
            ("CRYSTALLINE_DATABASE_BACKEND", "postgres"),
            (
                "CRYSTALLINE_DATABASE_URL",
                "postgres://u:secret@db/crystalline",
            ),
        ])
        .unwrap();
        let overrides = ov.active_overrides();

        let url = overrides
            .iter()
            .find(|(_, key, _)| key == "database.url")
            .expect("database.url override present");
        assert_eq!(url.0, "CRYSTALLINE_DATABASE_URL");
        assert_eq!(url.2, "(set)", "the url value must never be shown");

        let backend = overrides
            .iter()
            .find(|(_, key, _)| key == "database.backend")
            .expect("database.backend override present");
        assert_eq!(backend.2, "postgres", "a non-secret value is shown as-is");
    }

    /// The single sign-on client secret is a credential on the same terms as
    /// the database url: `crystalline doctor` lists which variables are
    /// active, and it must be able to say "this one is set" without printing
    /// what it is set to.
    #[test]
    fn active_overrides_masks_the_oidc_client_secret() {
        let ov = overlay(&[
            ("CRYSTALLINE_AUTH_OIDC_CLIENT_ID", "app-1234"),
            ("CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET", "hunter2"),
        ])
        .unwrap();
        let overrides = ov.active_overrides();

        let secret = overrides
            .iter()
            .find(|(_, key, _)| key == "auth.oidc.client_secret")
            .expect("auth.oidc.client_secret override present");
        assert_eq!(secret.0, "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET");
        assert_eq!(secret.2, settings::SECRET_DISPLAY);

        let id = overrides
            .iter()
            .find(|(_, key, _)| key == "auth.oidc.client_id")
            .expect("auth.oidc.client_id override present");
        assert_eq!(id.2, "app-1234", "the client id is not a secret");
    }

    /// An overlay reaches a log line or a panic message as a whole struct, so
    /// its `Debug` redacts every credential it carries, not only the token.
    #[test]
    fn debug_redacts_every_credential_in_the_overlay() {
        let ov = overlay(&[
            ("CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET", "hunter2"),
            ("CRYSTALLINE_DATABASE_BACKEND", "postgres"),
            (
                "CRYSTALLINE_DATABASE_URL",
                "postgres://u:secret@db/crystalline",
            ),
            ("CRYSTALLINE_GITHUB_TOKEN", "ghp_notreal"),
        ])
        .unwrap();

        let rendered = format!("{ov:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(!rendered.contains("postgres://"), "{rendered}");
        assert!(!rendered.contains("ghp_notreal"), "{rendered}");
        // The keys themselves still show, so the render stays diagnosable.
        assert!(rendered.contains("auth.oidc.client_secret"), "{rendered}");
    }

    #[test]
    fn config_path_is_captured_and_tilde_expanded() {
        let ov = overlay(&[("CRYSTALLINE_CONFIG", "/etc/crystalline/config.yaml")]).unwrap();
        assert_eq!(
            ov.config_path(),
            Some(Path::new("/etc/crystalline/config.yaml"))
        );
        assert!(!ov.is_empty(), "a config path is a non-empty overlay");
    }

    #[test]
    fn resolve_config_path_prefers_flag_then_env_then_default() {
        let flag = Path::new("/flag/config.yaml");
        let env = Path::new("/env/config.yaml");

        assert_eq!(
            resolve_config_path(Some(flag), Some(env)).unwrap(),
            PathBuf::from("/flag/config.yaml"),
            "the flag beats the environment"
        );
        assert_eq!(
            resolve_config_path(None, Some(env)).unwrap(),
            PathBuf::from("/env/config.yaml"),
            "the environment beats the default"
        );
        assert_eq!(
            resolve_config_path(Some(flag), None).unwrap(),
            PathBuf::from("/flag/config.yaml"),
            "the flag alone resolves to itself"
        );
    }

    // --- env-defined domains -------------------------------------------------

    #[test]
    fn a_domain_name_is_lowercased_with_underscores_mapped_to_hyphens() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM_KNOWLEDGE", "/k/team"),
            ("CRYSTALLINE_DOMAIN_BRAND", "/k/brand"),
            ("CRYSTALLINE_DOMAIN_TEAM_A", "/k/a"),
            ("CRYSTALLINE_DOMAIN_TEAM123", "/k/123"),
        ])
        .unwrap();

        assert!(ov.env_domain("team-knowledge").is_some());
        assert!(ov.env_domain("brand").is_some());
        assert!(ov.env_domain("team-a").is_some());
        assert!(ov.env_domain("team123").is_some());

        let team = ov.env_domain("team-knowledge").unwrap();
        assert_eq!(team.var, "CRYSTALLINE_DOMAIN_TEAM_KNOWLEDGE");
        assert_eq!(
            team.entry.file_path().as_deref(),
            Some(Path::new("/k/team"))
        );
        assert!(team.entry.origin.is_none());
        assert!(!ov.is_empty());
    }

    #[test]
    fn a_domain_name_with_an_illegal_character_is_rejected_naming_the_variable() {
        let err = overlay(&[("CRYSTALLINE_DOMAIN_TEAM-X", "/k/team")]).unwrap_err();
        assert!(
            err.to_string().contains("CRYSTALLINE_DOMAIN_TEAM-X"),
            "{err}"
        );
    }

    #[test]
    fn an_empty_domain_path_is_rejected_naming_the_variable() {
        let err = overlay(&[("CRYSTALLINE_DOMAIN_TEAM", "   ")]).unwrap_err();
        assert!(err.to_string().contains("CRYSTALLINE_DOMAIN_TEAM"), "{err}");
        assert!(err.to_string().contains("path"), "{err}");
    }

    #[test]
    fn an_origin_attaches_a_repo_with_no_subpath_or_branch() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand-knowledge"),
        ])
        .unwrap();
        let origin = ov
            .env_domain("team")
            .unwrap()
            .entry
            .origin
            .as_ref()
            .unwrap();
        assert_eq!(origin.repo, "acme/brand-knowledge");
        assert_eq!(origin.path, None);
        assert_eq!(origin.branch, None);
        assert_eq!(origin.branch(), "main");
        assert_eq!(origin.poll_secs, None);
    }

    #[test]
    fn an_empty_origin_value_reads_as_no_attachment() {
        // `VAR=` means unset for every other variable; a blanked `_ORIGIN`
        // therefore leaves a plain local domain instead of failing startup,
        // even when no base variable exists for it at all.
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", ""),
            ("CRYSTALLINE_DOMAIN_LONER_ORIGIN", ""),
        ])
        .unwrap();
        assert!(ov.env_domain("team").unwrap().entry.origin.is_none());
        assert!(ov.env_domain("loner").is_none());
    }

    #[test]
    fn an_origin_reads_a_subpath() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            (
                "CRYSTALLINE_DOMAIN_TEAM_ORIGIN",
                "acme/monorepo/teams/brand",
            ),
        ])
        .unwrap();
        let origin = ov
            .env_domain("team")
            .unwrap()
            .entry
            .origin
            .as_ref()
            .unwrap();
        assert_eq!(origin.repo, "acme/monorepo");
        assert_eq!(origin.path.as_deref(), Some("teams/brand"));
        assert_eq!(origin.branch, None);
    }

    #[test]
    fn an_origin_reads_a_branch_off_the_last_at() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand@release"),
        ])
        .unwrap();
        let origin = ov
            .env_domain("team")
            .unwrap()
            .entry
            .origin
            .as_ref()
            .unwrap();
        assert_eq!(origin.repo, "acme/brand");
        assert_eq!(origin.path, None);
        assert_eq!(origin.branch.as_deref(), Some("release"));
    }

    #[test]
    fn an_origin_reads_a_subpath_and_a_branch_together() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            (
                "CRYSTALLINE_DOMAIN_TEAM_ORIGIN",
                "acme/monorepo/teams/brand@release",
            ),
        ])
        .unwrap();
        let origin = ov
            .env_domain("team")
            .unwrap()
            .entry
            .origin
            .as_ref()
            .unwrap();
        assert_eq!(origin.repo, "acme/monorepo");
        assert_eq!(origin.path.as_deref(), Some("teams/brand"));
        assert_eq!(origin.branch.as_deref(), Some("release"));
    }

    #[test]
    fn an_origin_with_an_empty_branch_is_rejected_naming_the_variable() {
        let err = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand@"),
        ])
        .unwrap_err();
        assert!(
            err.to_string().contains("CRYSTALLINE_DOMAIN_TEAM_ORIGIN"),
            "{err}"
        );
        assert!(err.to_string().contains("branch"), "{err}");
    }

    /// A subpath that climbs out of the repository is refused at load,
    /// naming the variable, the way `domain add --origin`, `add_domain` and
    /// the JSON API refuse it.
    #[test]
    fn an_origin_with_a_traversal_path_is_rejected_naming_the_variable() {
        for value in [
            "acme/monorepo/../../etc",
            "acme/monorepo/teams/../../secrets@main",
            "acme/monorepo/teams//brand",
            "acme/monorepo/teams\\brand",
            "acme/monorepo/%2e%2e/x",
        ] {
            let err = overlay(&[
                ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
                ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", value),
            ])
            .unwrap_err()
            .to_string();
            assert!(
                err.starts_with("invalid environment variable CRYSTALLINE_DOMAIN_TEAM_ORIGIN: "),
                "{value}: {err}"
            );
            assert!(
                err.contains("is not a valid path within the repository"),
                "{value}: {err}"
            );
        }
    }

    /// A repository name GitHub cannot have is refused at load too.
    #[test]
    fn an_origin_with_an_invalid_repository_name_is_rejected_naming_the_variable() {
        for value in [
            "acme/brand knowledge",
            "acme/..",
            "ac me/brand",
            "acme/br%61nd@main",
        ] {
            let err = overlay(&[
                ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
                ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", value),
            ])
            .unwrap_err()
            .to_string();
            assert!(
                err.starts_with("invalid environment variable CRYSTALLINE_DOMAIN_TEAM_ORIGIN: "),
                "{value}: {err}"
            );
            assert!(err.contains("is not a valid repository"), "{value}: {err}");
        }
    }

    #[test]
    fn an_orphan_origin_with_no_base_domain_is_rejected() {
        let err = overlay(&[("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand")]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CRYSTALLINE_DOMAIN_TEAM_ORIGIN"), "{msg}");
        assert!(msg.contains("CRYSTALLINE_DOMAIN_TEAM"), "{msg}");
    }

    #[test]
    fn an_origin_may_precede_its_base_domain_in_the_iterator() {
        // The two variables are collected before either is resolved, so order
        // in the environment does not matter.
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand"),
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
        ])
        .unwrap();
        assert_eq!(
            ov.env_domain("team")
                .unwrap()
                .entry
                .origin
                .as_ref()
                .unwrap()
                .repo,
            "acme/brand"
        );
    }

    #[test]
    fn a_review_variable_turns_the_mode_on_and_a_stray_one_is_fatal() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand"),
            ("CRYSTALLINE_DOMAIN_TEAM_REVIEW", "overlay"),
            ("CRYSTALLINE_DOMAIN_SOLO", "/k/solo"),
        ])
        .unwrap();
        assert!(
            ov.env_domain("team").unwrap().entry.is_overlay(),
            "the domain the variable names reviews changes"
        );
        assert!(
            !ov.env_domain("solo").unwrap().entry.is_overlay(),
            "and a domain with no such variable takes them directly"
        );

        // Order does not matter: the variables are collected before any of them
        // is resolved, exactly as an origin attachment is.
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM_REVIEW", "overlay"),
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
        ])
        .unwrap();
        assert!(ov.env_domain("team").unwrap().entry.is_overlay());

        // `VAR=` reads as unset, the way every other variable here does.
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_REVIEW", ""),
            ("CRYSTALLINE_DOMAIN_LONER_REVIEW", ""),
        ])
        .unwrap();
        assert!(!ov.env_domain("team").unwrap().entry.is_overlay());
        assert!(ov.env_domain("loner").is_none());

        // A review variable naming a domain the environment does not define is
        // fatal, the way a stray `_ORIGIN` is: it is a deployment that believes
        // it turned review on somewhere it did not.
        let err = overlay(&[("CRYSTALLINE_DOMAIN_TEAM_REVIEW", "overlay")]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CRYSTALLINE_DOMAIN_TEAM_REVIEW"), "{msg}");
        assert!(msg.contains("CRYSTALLINE_DOMAIN_TEAM"), "{msg}");

        // And a value that names no mode is fatal naming the variable and what
        // it will take, rather than being read as "off".
        let err = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_REVIEW", "yes"),
        ])
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CRYSTALLINE_DOMAIN_TEAM_REVIEW"), "{msg}");
        assert!(msg.contains("overlay"), "{msg}");
    }

    #[test]
    fn a_readers_variable_is_read_and_a_stray_or_bad_one_is_fatal() {
        use crate::params::Readers;
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM_READERS", "Shared"),
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand"),
            ("CRYSTALLINE_DOMAIN_OPS", "/k/ops"),
            ("CRYSTALLINE_DOMAIN_OPS_ORIGIN", "acme/ops"),
            ("CRYSTALLINE_DOMAIN_OPS_READERS", ""),
        ])
        .unwrap();
        let team = ov.env_domain("team").unwrap();
        assert_eq!(team.readers, Some(Readers::Shared));
        assert_eq!(team.readers_var(), "CRYSTALLINE_DOMAIN_TEAM_READERS");
        // `VAR=` reads as unset.
        assert_eq!(ov.env_domain("ops").unwrap().readers, None);
        assert!(ov.env_domain("team-readers").is_none());

        // No base domain, no origin, or a value nobody knows: fatal, naming
        // the variable.
        for vars in [
            vec![("CRYSTALLINE_DOMAIN_TEAM_READERS", "private")],
            vec![
                ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
                ("CRYSTALLINE_DOMAIN_TEAM_READERS", "private"),
            ],
            vec![
                ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
                ("CRYSTALLINE_DOMAIN_TEAM_ORIGIN", "acme/brand"),
                ("CRYSTALLINE_DOMAIN_TEAM_READERS", "everyone"),
            ],
        ] {
            let msg = overlay(&vars).unwrap_err().to_string();
            assert!(msg.contains("CRYSTALLINE_DOMAIN_TEAM_READERS"), "{msg}");
        }
    }

    #[test]
    fn a_domain_whose_fragment_ends_in_review_cannot_be_env_defined() {
        // The suffix is load-bearing: `CRYSTALLINE_DOMAIN_CODE_REVIEW` is read
        // as review mode for a domain named `code`, never as a domain named
        // `code-review`. The grammar note on this module says so, and this is
        // what holds it.
        let err = overlay(&[("CRYSTALLINE_DOMAIN_CODE_REVIEW", "/k/code-review")]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CRYSTALLINE_DOMAIN_CODE_REVIEW"), "{msg}");
        assert!(msg.contains("CRYSTALLINE_DOMAIN_CODE"), "{msg}");
    }

    #[test]
    fn an_env_domain_beats_a_file_domain_of_the_same_name() {
        let mut file = GlobalConfig::default();
        file.domains
            .insert("team".to_string(), DomainEntry::file("/file/team"));

        let ov = overlay(&[("CRYSTALLINE_DOMAIN_TEAM", "/env/team")]).unwrap();
        let effective = ov.apply(&file);

        assert_eq!(
            effective
                .domains
                .get("team")
                .unwrap()
                .file_path()
                .as_deref(),
            Some(Path::new("/env/team")),
            "the env domain wins over the file entry"
        );
        assert_eq!(ov.shadowed_domains(&file), vec!["team"]);
    }

    #[test]
    fn shadowed_domains_is_empty_when_no_env_domain_collides() {
        let mut file = GlobalConfig::default();
        file.domains
            .insert("brand".to_string(), DomainEntry::file("/file/brand"));
        let ov = overlay(&[("CRYSTALLINE_DOMAIN_TEAM", "/env/team")]).unwrap();
        assert!(ov.shadowed_domains(&file).is_empty());
    }

    #[test]
    fn env_domains_lists_every_env_domain() {
        let ov = overlay(&[
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
            ("CRYSTALLINE_DOMAIN_BRAND", "/k/brand"),
        ])
        .unwrap();
        let names: Vec<&String> = ov.env_domains().map(|(name, _)| name).collect();
        assert!(names.iter().any(|n| n.as_str() == "team"));
        assert!(names.iter().any(|n| n.as_str() == "brand"));
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn an_environment_domain_is_always_explicitly_named() {
        let domains = resolve_env_domains(
            vec![(
                "CRYSTALLINE_DOMAIN_TEAM_KNOWLEDGE".to_string(),
                "/tmp/tk".to_string(),
            )],
            vec![],
            vec![],
            vec![],
        )
        .unwrap();
        assert_eq!(
            domains["team-knowledge"].entry.name_origin,
            Some(crystalline_core::config::NameOrigin::Explicit)
        );
    }

    #[test]
    fn active_overrides_includes_env_domains() {
        let ov = overlay(&[
            ("CRYSTALLINE_GITHUB_ENABLED", "true"),
            ("CRYSTALLINE_DOMAIN_TEAM", "/k/team"),
        ])
        .unwrap();
        let overrides = ov.active_overrides();

        let domain = overrides
            .iter()
            .find(|(_, key, _)| key == "domain.team")
            .expect("the env domain is listed among the active overrides");
        assert_eq!(domain.0, "CRYSTALLINE_DOMAIN_TEAM");
        assert_eq!(domain.2, "/k/team");

        assert!(
            overrides.iter().any(|(_, key, _)| key == "github.enabled"),
            "setting overrides are still listed alongside domains"
        );
    }

    // --- the GitHub token -----------------------------------------------------

    #[test]
    fn the_github_token_is_picked_up() {
        let ov = overlay(&[("CRYSTALLINE_GITHUB_TOKEN", "gho_SECRETSECRET")]).unwrap();
        assert_eq!(ov.github_token(), Some("gho_SECRETSECRET"));
        assert!(!ov.is_empty());
    }

    #[test]
    fn an_empty_github_token_is_ignored() {
        let ov = overlay(&[("CRYSTALLINE_GITHUB_TOKEN", "")]).unwrap();
        assert_eq!(ov.github_token(), None);
        assert!(ov.is_empty());
    }

    #[test]
    fn no_github_token_variable_leaves_the_accessor_none() {
        let ov = overlay(&[]).unwrap();
        assert_eq!(ov.github_token(), None);
    }

    #[test]
    fn active_overrides_masks_the_github_token() {
        let ov = overlay(&[("CRYSTALLINE_GITHUB_TOKEN", "gho_SECRETSECRET")]).unwrap();
        let overrides = ov.active_overrides();
        let token = overrides
            .iter()
            .find(|(_, key, _)| key == "github.token")
            .expect("the token is listed among the active overrides");
        assert_eq!(token.0, "CRYSTALLINE_GITHUB_TOKEN");
        assert_eq!(token.2, "(set)", "the token value must never be shown");
        for (_, _, value) in &overrides {
            assert!(!value.contains("SECRET"), "{value}");
        }
    }

    #[test]
    fn active_overrides_omits_the_github_token_entry_when_unset() {
        let ov = overlay(&[("CRYSTALLINE_GITHUB_ENABLED", "true")]).unwrap();
        assert!(
            !ov.active_overrides()
                .iter()
                .any(|(_, key, _)| key == "github.token")
        );
    }

    #[test]
    fn debug_output_of_the_overlay_never_shows_the_github_token_or_a_prefix_of_it() {
        let ov = overlay(&[
            ("CRYSTALLINE_GITHUB_ENABLED", "true"),
            ("CRYSTALLINE_GITHUB_TOKEN", "gho_SECRETSECRET"),
        ])
        .unwrap();
        let debugged = format!("{ov:?}");
        assert!(!debugged.contains("SECRET"), "{debugged}");
        assert!(debugged.contains("<redacted>"), "{debugged}");
        // Everything else still prints, so the redaction is targeted rather
        // than blanking the whole struct.
        assert!(debugged.contains("github.enabled"), "{debugged}");
    }

    #[test]
    fn the_first_admin_variables_are_reserved() {
        for name in [
            "CRYSTALLINE_ADMIN_NAME",
            "CRYSTALLINE_ADMIN_NAME_FILE",
            "CRYSTALLINE_ADMIN_PASSWORD",
            "CRYSTALLINE_ADMIN_PASSWORD_FILE",
        ] {
            assert!(is_reserved(name), "{name}");
        }
    }

    #[test]
    fn the_remote_source_variables_are_reserved_and_the_deadline_is_a_setting() {
        assert!(is_reserved("CRYSTALLINE_REMOTE_URL"));
        assert!(is_reserved("CRYSTALLINE_REMOTE_TOKEN"));
        assert!(is_reserved("CRYSTALLINE_REMOTE_DOMAINS"));
        let ov = overlay(&[("CRYSTALLINE_REMOTE_DEADLINE_MS", "700")]).unwrap();
        assert_eq!(ov.apply(&GlobalConfig::default()).remote_deadline_ms(), 700);
    }

    /// A map file reader, so no overlay test touches the disk.
    fn reading(files: &[(&str, &str)]) -> impl Fn(&Path) -> std::io::Result<String> + use<> {
        let map: HashMap<PathBuf, String> = files
            .iter()
            .map(|(k, v)| (PathBuf::from(k), v.to_string()))
            .collect();
        move |p| {
            map.get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
        }
    }

    fn overlay_reading(
        pairs: &[(&str, &str)],
        files: &[(&str, &str)],
    ) -> Result<EnvOverlay, OverlayError> {
        EnvOverlay::from_vars_reading(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>(),
            reading(files),
        )
    }

    #[test]
    fn the_github_token_reads_plain_and_from_a_file() {
        let plain = overlay_reading(&[("CRYSTALLINE_GITHUB_TOKEN", "ghp_plain")], &[]).unwrap();
        assert_eq!(plain.github_token(), Some("ghp_plain"));

        let file = overlay_reading(
            &[("CRYSTALLINE_GITHUB_TOKEN_FILE", "/run/secrets/gh")],
            &[("/run/secrets/gh", "ghp_file\r\n")],
        )
        .unwrap();
        assert_eq!(file.github_token(), Some("ghp_file"));
        let (var, key, shown) = file
            .active_overrides()
            .into_iter()
            .find(|(_, key, _)| key == "github.token")
            .unwrap();
        assert_eq!(
            (var.as_str(), key.as_str(), shown.as_str()),
            ("CRYSTALLINE_GITHUB_TOKEN_FILE", "github.token", "(set)"),
            "the variable that is actually set is the one named"
        );
        assert!(!format!("{file:?}").contains("ghp_file"));
    }

    const APP_KEY: &str = include_str!("../../remote/tests/fixtures/app-key-pkcs1.pem");

    fn vault_app(app_id: u64) -> AppCredentials {
        AppCredentials {
            app_id,
            client_id: "Iv23liVAULT".to_string(),
            client_secret: None,
            private_key: APP_KEY.to_string(),
            webhook_secret: None,
            slug: None,
            host: "github.com".to_string(),
        }
    }

    /// Env > Vault: the environment's App wins while the vault holds a saved
    /// one, and the vault is not asked; without the environment the vault's
    /// App is the one. Nothing is read from or written to the state folder,
    /// even for a home that is file-only.
    #[test]
    fn env_app_wins_over_a_vault_row() {
        use crate::engine::AppHome;
        use crate::test_vault::{guard, install_memory, key};
        let _guard = guard();
        let vault = install_memory(key(7));
        let dir = tempfile::tempdir().unwrap();
        crystalline_remote::AppStore::lookup(None, dir.path())
            .unwrap()
            .store
            .save(&vault_app(99))
            .unwrap();
        assert!(vault.has("github-app"));
        let env = overlay_reading(
            &[
                ("CRYSTALLINE_GITHUB_APP_ID", "4242"),
                ("CRYSTALLINE_GITHUB_APP_CLIENT_ID", "Iv23liSAMPLE"),
                ("CRYSTALLINE_GITHUB_APP_PRIVATE_KEY", APP_KEY),
            ],
            &[],
        )
        .unwrap();
        for file_only in [true, false] {
            let home = AppHome::new(None, dir.path().to_path_buf(), file_only);
            let calls = vault.calls();
            let app = home.configured(&env).unwrap().expect("the env App");
            assert_eq!(app.app_id, 4242);
            assert_eq!(vault.calls(), calls, "the vault is not asked");
            let saved = home
                .configured(&EnvOverlay::default())
                .unwrap()
                .expect("the vault's App");
            assert_eq!(saved.app_id, 99);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// In vault mode the App home never reads or writes the state folder: a
    /// leftover App file and keychain marker are not read, presence answers
    /// "may be saved" without asking the vault, the store lock writes no
    /// file and a remove deletes the vault row and leaves the leftovers
    /// alone.
    #[test]
    fn app_home_in_vault_mode_leaves_the_state_folder_alone() {
        use crate::engine::AppHome;
        use crate::test_vault::{guard, install_memory, key};
        let _guard = guard();
        let dir = tempfile::tempdir().unwrap();
        crystalline_remote::AppStore::file_fallback(dir.path())
            .save_marked(&vault_app(1), dir.path())
            .unwrap();
        std::fs::write(dir.path().join("github-app.present"), "github.com").unwrap();
        let leftovers = |dir: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let before = leftovers(dir.path());
        let vault = install_memory(key(7));
        let home = AppHome::new(None, dir.path().to_path_buf(), true);
        assert!(
            home.lookup().unwrap().credentials.is_none(),
            "the leftover file is not read"
        );
        drop(crystalline_remote::AppStoreLock::acquire(dir.path()).unwrap());
        home.lookup().unwrap().store.save(&vault_app(2)).unwrap();
        assert_eq!(
            home.remove(&EnvOverlay::default()).unwrap(),
            Default::default()
        );
        assert!(!vault.has("github-app"), "the vault row is deleted");
        assert_eq!(
            leftovers(dir.path()),
            before,
            "the state folder is untouched"
        );
    }

    /// In vault mode `maybe_saved` answers without any I/O: no vault call
    /// (its callers are on the request path), no state folder read, and
    /// "may be saved" whether a row exists or not, so a caller fails closed
    /// until the App load settles.
    #[test]
    fn maybe_saved_in_vault_mode_makes_no_vault_call() {
        use crate::engine::AppHome;
        use crate::test_vault::{guard, install_memory, key};
        let _guard = guard();
        let vault = install_memory(key(7));
        let dir = tempfile::tempdir().unwrap();
        let home = AppHome::new(None, dir.path().to_path_buf(), false);
        assert!(home.maybe_saved());
        assert_eq!(vault.calls(), 0, "the vault was asked");
        // `presence` is off the request path and asks the vault: no App is
        // sealed, so none is configured.
        assert!(
            home.presence(&EnvOverlay::default())
                == crystalline_core::config::GithubAppPresence::None
        );
        assert!(vault.calls() > 0, "presence asks the vault");
        crystalline_remote::vault::clear();
        crystalline_remote::vault::require();
        assert!(home.maybe_saved(), "a required vault fails closed too");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn env_app_needs_id_client_id_and_key_together() {
        let err = overlay_reading(&[("CRYSTALLINE_GITHUB_APP_ID", "4242")], &[]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CRYSTALLINE_GITHUB_APP_PRIVATE_KEY"), "{msg}");
        assert!(msg.contains("CRYSTALLINE_GITHUB_APP_CLIENT_ID"), "{msg}");
        assert!(
            !msg.contains("CRYSTALLINE_GITHUB_APP_ID"),
            "only the missing ones: {msg}"
        );

        // A lone optional secret is also "any set".
        let err =
            overlay_reading(&[("CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET", "w")], &[]).unwrap_err();
        assert!(
            err.to_string().contains("CRYSTALLINE_GITHUB_APP_ID"),
            "{err}"
        );
    }

    #[test]
    fn env_app_private_key_reads_from_its_file_form() {
        let ov = overlay_reading(
            &[
                ("CRYSTALLINE_GITHUB_APP_ID", "4242"),
                ("CRYSTALLINE_GITHUB_APP_CLIENT_ID", "Iv23liSAMPLE"),
                ("CRYSTALLINE_GITHUB_APP_CLIENT_SECRET", "clientsecret"),
                (
                    "CRYSTALLINE_GITHUB_APP_PRIVATE_KEY_FILE",
                    "/run/secrets/key",
                ),
                (
                    "CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET_FILE",
                    "/run/secrets/hook",
                ),
            ],
            &[
                ("/run/secrets/key", APP_KEY),
                ("/run/secrets/hook", "hooksecret\n"),
            ],
        )
        .unwrap();
        let app = ov
            .github_app(Some("https://ghes.example/api/v3"))
            .expect("the App is configured")
            .unwrap();
        assert_eq!(app.app_id, 4242);
        assert_eq!(app.client_id, "Iv23liSAMPLE");
        assert_eq!(
            app.private_key,
            APP_KEY.strip_suffix('\n').unwrap_or(APP_KEY)
        );
        assert_eq!(app.webhook_secret.as_deref(), Some("hooksecret"));
        assert_eq!(app.client_secret.as_deref(), Some("clientsecret"));
        assert_eq!(
            app.host, "ghes.example",
            "the host follows the effective github.api_url, which may come from config.yaml"
        );
        assert!(!ov.is_empty());

        let shown = ov.active_overrides();
        assert!(
            shown.iter().any(
                |(var, key, value)| var == "CRYSTALLINE_GITHUB_APP_PRIVATE_KEY_FILE"
                    && key == "github.app.private_key"
                    && value == "(set)"
            ),
            "{shown:?}"
        );
        let debugged = format!("{ov:?}");
        assert!(!debugged.contains("hooksecret") && !debugged.contains("clientsecret"));
        assert!(!debugged.contains("BEGIN"), "{debugged}");
    }

    #[test]
    fn env_app_defaults_to_github_com_and_flags_an_unusable_id_or_key() {
        let ov = overlay_reading(
            &[
                ("CRYSTALLINE_GITHUB_APP_ID", "4242"),
                ("CRYSTALLINE_GITHUB_APP_CLIENT_ID", "Iv23liSAMPLE"),
                ("CRYSTALLINE_GITHUB_APP_PRIVATE_KEY", APP_KEY),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(ov.github_app(None).unwrap().unwrap().host, "github.com");

        let bad_key = overlay_reading(
            &[
                ("CRYSTALLINE_GITHUB_APP_ID", "4242"),
                ("CRYSTALLINE_GITHUB_APP_CLIENT_ID", "c"),
                ("CRYSTALLINE_GITHUB_APP_PRIVATE_KEY", "SECRETNOTAKEY"),
            ],
            &[],
        )
        .unwrap();
        let msg = bad_key.github_app(None).unwrap().unwrap_err();
        assert!(!msg.contains("SECRETNOTAKEY"), "{msg}");

        let bad_id = overlay_reading(
            &[
                ("CRYSTALLINE_GITHUB_APP_ID", "forty-two"),
                ("CRYSTALLINE_GITHUB_APP_CLIENT_ID", "c"),
                ("CRYSTALLINE_GITHUB_APP_PRIVATE_KEY", APP_KEY),
            ],
            &[],
        )
        .unwrap();
        assert!(
            bad_id
                .github_app(None)
                .unwrap()
                .unwrap_err()
                .contains("CRYSTALLINE_GITHUB_APP_ID")
        );
        assert!(
            overlay_reading(&[], &[])
                .unwrap()
                .github_app(None)
                .is_none()
        );
    }

    #[test]
    fn the_oidc_client_secret_reads_plain_and_from_a_file() {
        let plain =
            overlay_reading(&[("CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET", "s3cret")], &[]).unwrap();
        let effective = plain.apply(&GlobalConfig::default());
        assert_eq!(
            effective
                .auth
                .as_ref()
                .unwrap()
                .oidc
                .as_ref()
                .unwrap()
                .client_secret
                .as_deref(),
            Some("s3cret")
        );

        let file = overlay_reading(
            &[(
                "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE",
                "/run/secrets/oidc",
            )],
            &[("/run/secrets/oidc", "s3cret-from-file\n")],
        )
        .unwrap();
        let effective = file.apply(&GlobalConfig::default());
        assert_eq!(
            effective
                .auth
                .as_ref()
                .unwrap()
                .oidc
                .as_ref()
                .unwrap()
                .client_secret
                .as_deref(),
            Some("s3cret-from-file")
        );
        let (var, _, shown) = file
            .active_overrides()
            .into_iter()
            .find(|(_, key, _)| key == "auth.oidc.client_secret")
            .unwrap();
        assert_eq!(var, "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE");
        assert_eq!(shown, settings::SECRET_DISPLAY);
    }

    #[test]
    fn the_remote_token_file_form_is_checked_at_load() {
        // The remote crate reads the value through `process_var`; the load
        // only refuses a bad pair or an unreadable file.
        assert!(
            overlay_reading(
                &[("CRYSTALLINE_REMOTE_TOKEN_FILE", "/run/secrets/cmt")],
                &[("/run/secrets/cmt", "cmt_x")],
            )
            .is_ok()
        );
        let err = overlay_reading(&[("CRYSTALLINE_REMOTE_TOKEN_FILE", "/nope")], &[])
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "CRYSTALLINE_REMOTE_TOKEN_FILE names /nope, which cannot be read (no such file)"
        );
    }

    #[test]
    fn an_empty_secret_file_is_refused_naming_the_variable_and_the_path() {
        // Only the line break the trim drops: a file that holds no secret
        // must not make the token read as unset without a word.
        let err = overlay_reading(
            &[("CRYSTALLINE_GITHUB_TOKEN_FILE", "/run/secrets/gh")],
            &[("/run/secrets/gh", "\n")],
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            err,
            "CRYSTALLINE_GITHUB_TOKEN_FILE names /run/secrets/gh, which is empty"
        );
    }

    #[test]
    fn each_secret_in_both_forms_is_refused_naming_both() {
        for plain in crystalline_core::secret_env::FILE_BACKED {
            let file = crystalline_core::secret_env::file_var(plain);
            let err = overlay_reading(
                &[(plain, "value-one"), (file.as_str(), "/run/secrets/x")],
                &[("/run/secrets/x", "value-two")],
            )
            .unwrap_err()
            .to_string();
            assert_eq!(err, format!("{plain} and {file} are both set; keep one"));
            assert!(!err.contains("value-"), "{err}");
        }
    }

    #[test]
    fn the_file_backed_names_match_this_crates_own() {
        let oidc = settings::registry()
            .iter()
            .find(|s| s.key == "auth.oidc.client_secret")
            .unwrap()
            .env_var();
        let backed = crystalline_core::secret_env::FILE_BACKED;
        assert!(backed.contains(&oidc.as_str()));
        assert!(backed.contains(&GITHUB_TOKEN_ENV));
        assert!(backed.contains(&"CRYSTALLINE_REMOTE_TOKEN"));
        for name in [
            GITHUB_APP_CLIENT_SECRET_ENV,
            GITHUB_APP_PRIVATE_KEY_ENV,
            GITHUB_APP_WEBHOOK_SECRET_ENV,
        ] {
            assert!(backed.contains(&name), "{name}");
        }
    }

    #[test]
    fn the_setup_token_variables_are_reserved() {
        assert!(is_reserved("CRYSTALLINE_SETUP_TOKEN"));
        assert!(is_reserved("CRYSTALLINE_SETUP_TOKEN_FILE"));
    }

    // --- the `CRYSTALLINE_EMBEDDINGS_*` variables ------------------------------

    fn bedrock_file_block() -> config::EmbeddingsConfig {
        config::EmbeddingsConfig {
            provider: "bedrock".to_string(),
            model: "us.cohere.embed-v4:0".to_string(),
            endpoint: None,
            api_key_env: None,
            region: Some("us-east-1".to_string()),
            dimensions: Some(512),
            background_requests_per_minute: Some(30),
            acceleration: Default::default(),
        }
    }

    /// Each variable sets its own key of the `embeddings` block.
    #[test]
    fn each_embeddings_variable_sets_its_key() {
        let ov = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "openai-compatible"),
            ("CRYSTALLINE_EMBEDDINGS_MODEL", "text-embedding-3-small"),
            ("CRYSTALLINE_EMBEDDINGS_ENDPOINT", "https://llm.example/v1"),
            ("CRYSTALLINE_EMBEDDINGS_API_KEY_ENV", "LLM_KEY"),
            ("CRYSTALLINE_EMBEDDINGS_REGION", "eu-central-1"),
            ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "768"),
            (
                "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
                "45",
            ),
        ])
        .unwrap();
        assert!(!ov.is_empty());
        let e = ov.apply(&GlobalConfig::default()).embeddings.unwrap();
        assert_eq!(e.provider, "openai-compatible");
        assert_eq!(e.model, "text-embedding-3-small");
        assert_eq!(e.endpoint.as_deref(), Some("https://llm.example/v1"));
        assert_eq!(e.api_key_env.as_deref(), Some("LLM_KEY"));
        assert_eq!(e.region.as_deref(), Some("eu-central-1"));
        assert_eq!(e.dimensions, Some(768));
        assert_eq!(e.background_requests_per_minute, Some(45));
    }

    /// A variable wins over the same key in the file, and a key no variable
    /// sets keeps the file's value.
    #[test]
    fn an_embeddings_variable_wins_over_the_file_key_by_key() {
        let file = GlobalConfig {
            embeddings: Some(bedrock_file_block()),
            ..Default::default()
        };
        let ov = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_REGION", "us-west-2"),
            ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "1024"),
        ])
        .unwrap();
        let e = ov.apply(&file).embeddings.unwrap();
        assert_eq!(e.region.as_deref(), Some("us-west-2"));
        assert_eq!(e.dimensions, Some(1024));
        assert_eq!(e.provider, "bedrock");
        assert_eq!(e.model, "us.cohere.embed-v4:0");
        assert_eq!(e.background_requests_per_minute, Some(30));
        // The file itself is never touched.
        assert_eq!(file.embeddings.unwrap().dimensions, Some(512));
    }

    /// With no file block, the provider and the model alone make one: the
    /// shape a pod configured only through the environment uses.
    #[test]
    fn the_environment_alone_makes_a_bedrock_block() {
        let ov = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "bedrock"),
            ("CRYSTALLINE_EMBEDDINGS_MODEL", "us.cohere.embed-v4:0"),
        ])
        .unwrap();
        assert!(ov.embeddings_over(None).unwrap().is_some());
        let e = ov.apply(&GlobalConfig::default()).embeddings.unwrap();
        assert_eq!(e.provider, "bedrock");
        assert_eq!(e.model, "us.cohere.embed-v4:0");
        assert_eq!(e.dimensions, None);
        assert_eq!(e.region, None);
    }

    /// No variable set leaves the file's block exactly as it is.
    #[test]
    fn no_embeddings_variable_leaves_the_file_block_alone() {
        let ov = overlay(&[]).unwrap();
        let block = bedrock_file_block();
        assert_eq!(ov.embeddings_over(Some(&block)).unwrap(), Some(block));
        assert_eq!(ov.embeddings_over(None).unwrap(), None);
    }

    /// With no file block, a provider without a model cannot make a block,
    /// and the refusal names both variables.
    #[test]
    fn a_provider_without_a_model_is_refused_naming_the_variables() {
        let ov = overlay(&[("CRYSTALLINE_EMBEDDINGS_PROVIDER", "bedrock")]).unwrap();
        let msg = ov.embeddings_over(None).unwrap_err().to_string();
        assert!(msg.contains("CRYSTALLINE_EMBEDDINGS_PROVIDER"), "{msg}");
        assert!(msg.contains("CRYSTALLINE_EMBEDDINGS_MODEL"), "{msg}");
        // A file block that has the model makes the same variable fine.
        let file = bedrock_file_block();
        let e = ov.embeddings_over(Some(&file)).unwrap().unwrap();
        assert_eq!(e.model, "us.cohere.embed-v4:0");
    }

    /// The block that names no model, as a file of 0.42.1 has it, alone and
    /// with `embeddings.acceleration` beside it.
    fn unnamed_blocks() -> [config::EmbeddingsConfig; 2] {
        ["", "acceleration: off\n"].map(|more| {
            serde_yaml_ng::from_str(&format!("provider: local\nmodel: ''\n{more}")).unwrap()
        })
    }

    /// Nothing that started before is refused: each variable alone lands on
    /// such a block, and what the block holds stays.
    #[test]
    fn one_variable_alone_lands_on_a_block_that_names_no_model() {
        for block in unnamed_blocks() {
            for (var, value) in [
                ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "local"),
                ("CRYSTALLINE_EMBEDDINGS_MODEL", "bge-small-en-v1.5"),
                (
                    "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
                    "10",
                ),
                ("CRYSTALLINE_EMBEDDINGS_ENDPOINT", "http://localhost:1"),
                ("CRYSTALLINE_EMBEDDINGS_REGION", "eu-central-1"),
                ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "512"),
            ] {
                let merged = overlay(&[(var, value)])
                    .unwrap()
                    .embeddings_over(Some(&block))
                    .unwrap_or_else(|e| panic!("{var} over {block:?}: {e}"))
                    .unwrap();
                assert_eq!(merged.acceleration, block.acceleration, "{var}");
            }
        }
    }

    /// Only a block that already holds `acceleration` can be one that never
    /// named a provider or a model, so only there a remote provider without
    /// a model is refused. No block at all is refused as before.
    #[test]
    fn a_remote_provider_without_a_model_is_refused_only_beside_acceleration() {
        let alone = overlay(&[("CRYSTALLINE_EMBEDDINGS_PROVIDER", "openai-compatible")]).unwrap();
        let [plain, chosen] = unnamed_blocks();
        let merged = alone.embeddings_over(Some(&plain)).unwrap().unwrap();
        assert_eq!(merged.provider, "openai-compatible");
        let msg = alone
            .embeddings_over(Some(&chosen))
            .unwrap_err()
            .to_string();
        assert!(
            msg.contains("CRYSTALLINE_EMBEDDINGS_MODEL") && msg.contains("openai-compatible"),
            "{msg}"
        );
        assert!(!msg.contains("no embeddings block"), "{msg}");
        let msg = alone.embeddings_over(None).unwrap_err().to_string();
        assert!(msg.contains("no embeddings block"), "{msg}");
    }

    /// The variable for acceleration does not make the start check and the
    /// merged configuration disagree.
    #[test]
    fn the_acceleration_variable_does_not_drop_another_embeddings_variable() {
        let env = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_ACCELERATION", "off"),
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "openai-compatible"),
        ])
        .unwrap();
        let [plain, _] = unnamed_blocks();
        env.embeddings_over(Some(&plain)).unwrap();
        let file = GlobalConfig {
            embeddings: Some(plain),
            ..Default::default()
        };
        let effective = env.apply(&file);
        assert!(effective.acceleration_off());
        assert_eq!(effective.embeddings.unwrap().provider, "openai-compatible");
    }

    /// The merged block goes through the file's checks, and a refusal names
    /// the variable.
    #[test]
    fn bedrock_dimensions_from_the_environment_are_checked_naming_the_variable() {
        let ov = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "bedrock"),
            ("CRYSTALLINE_EMBEDDINGS_MODEL", "us.cohere.embed-v4:0"),
            ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "384"),
        ])
        .unwrap();
        let msg = ov.embeddings_over(None).unwrap_err().to_string();
        assert!(msg.contains("CRYSTALLINE_EMBEDDINGS_DIMENSIONS"), "{msg}");
        assert!(msg.contains("256, 512, 1024 or 1536"), "{msg}");
        // The same value over a file block with bedrock is refused too.
        let only = overlay(&[("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "384")]).unwrap();
        let msg = only
            .embeddings_over(Some(&bedrock_file_block()))
            .unwrap_err()
            .to_string();
        assert!(msg.contains("CRYSTALLINE_EMBEDDINGS_DIMENSIONS"), "{msg}");
    }

    /// A value that is not a number where a number is wanted stops the
    /// parse, naming the variable.
    #[test]
    fn a_number_variable_that_is_not_a_number_is_refused_naming_it() {
        for (var, bad) in [
            ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "large"),
            ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "-1"),
            (
                "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
                "fast",
            ),
            ("CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE", "0"),
            (
                "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
                "2.5",
            ),
        ] {
            let msg = overlay(&[(var, bad)]).unwrap_err().to_string();
            assert!(msg.contains(var), "{var}={bad}: {msg}");
        }
    }

    /// An empty value counts as unset, as for every other variable.
    #[test]
    fn an_empty_embeddings_variable_counts_as_unset() {
        let ov = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", ""),
            ("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", ""),
        ])
        .unwrap();
        assert!(ov.is_empty());
        assert!(ov.active_overrides().is_empty());
        let block = bedrock_file_block();
        assert_eq!(ov.embeddings_over(Some(&block)).unwrap(), Some(block));
    }

    /// `crystalline doctor` and `status` see the environment as the source.
    /// Nothing among these is secret, so every value is shown.
    #[test]
    fn active_overrides_lists_the_embeddings_variables() {
        let ov = overlay(&[
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "bedrock"),
            ("CRYSTALLINE_EMBEDDINGS_MODEL", "us.cohere.embed-v4:0"),
            ("CRYSTALLINE_EMBEDDINGS_API_KEY_ENV", "LLM_KEY"),
            (
                "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
                "60",
            ),
        ])
        .unwrap();
        let overrides = ov.active_overrides();
        for (var, key, value) in [
            (
                "CRYSTALLINE_EMBEDDINGS_PROVIDER",
                "embeddings.provider",
                "bedrock",
            ),
            (
                "CRYSTALLINE_EMBEDDINGS_MODEL",
                "embeddings.model",
                "us.cohere.embed-v4:0",
            ),
            (
                "CRYSTALLINE_EMBEDDINGS_API_KEY_ENV",
                "embeddings.api_key_env",
                "LLM_KEY",
            ),
            (
                "CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE",
                "embeddings.background_requests_per_minute",
                "60",
            ),
        ] {
            assert!(
                overrides
                    .iter()
                    .any(|(v, k, d)| v == var && k == key && d == value),
                "{var} missing from {overrides:?}"
            );
        }
        assert_eq!(overrides.len(), 4, "{overrides:?}");
    }

    /// The load chokepoint stops on a block the variables cannot make, so a
    /// pod with a bad setting does not start, and takes the merged block when
    /// they can.
    #[test]
    fn load_refuses_a_bad_embeddings_merge_and_applies_a_good_one() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        let bad = overlay(&[("CRYSTALLINE_EMBEDDINGS_PROVIDER", "bedrock")]).unwrap();
        let msg = load_with_overlay(Some(&path), bad)
            .err()
            .unwrap()
            .to_string();
        assert!(msg.contains("CRYSTALLINE_EMBEDDINGS_MODEL"), "{msg}");

        std::fs::write(
            &path,
            "embeddings:\n  provider: bedrock\n  model: us.cohere.embed-v4:0\n",
        )
        .unwrap();
        let good = overlay(&[("CRYSTALLINE_EMBEDDINGS_REGION", "us-west-2")]).unwrap();
        let loaded = load_with_overlay(Some(&path), good).unwrap();
        let e = loaded.effective.embeddings.unwrap();
        assert_eq!(e.region.as_deref(), Some("us-west-2"));
        assert_eq!(loaded.file.embeddings.unwrap().region, None);
    }

    /// In document mode the check runs on the base and the document merged,
    /// where an embeddings block from either one counts.
    #[test]
    fn attach_document_checks_the_embeddings_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(
            &path,
            "database:\n  backend: postgres\n  url: postgres://h/db\n",
        )
        .unwrap();
        let ov = overlay(&[("CRYSTALLINE_EMBEDDINGS_DIMENSIONS", "384")]).unwrap();
        let mut loaded = load_with_overlay(Some(&path), ov).unwrap();
        let doc = std::sync::Arc::new(crate::persisted::MemoryDocument::default());
        let err = loaded
            .attach_document(
                doc,
                Some(serde_json::json!({
                    "embeddings": { "provider": "bedrock", "model": "us.cohere.embed-v4:0" }
                })),
            )
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("CRYSTALLINE_EMBEDDINGS_DIMENSIONS"),
            "{err}"
        );
        // Nothing was attached and the base is still the file.
        assert!(loaded.document.is_none() && loaded.base.is_none());
        assert!(loaded.file.database.is_some());
    }
}
